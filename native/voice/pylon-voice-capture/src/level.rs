// How loud the microphone is, and what that level decides: the Electron client's speech level
// reader (`createSpeechLevelReader`, soup/localAudio.js) and its activity rules
// (lib/levelActivity.js), rule for rule. The level is the RMS of the last 1024 samples of a
// speech band (85 Hz high-pass, 4 kHz low-pass), mapped from −60…−5 dBFS onto 0…100 and smoothed
// with a 35 ms attack and a 180 ms release over the time that really passed between readings.
// A second, "wide" reading on the same scale goes on under 0, down to −100 dBFS.

use crate::BLOCK;

/// The reader's scale: these dBFS map to 0 and 100.
pub const LEVEL_FLOOR_DB: f64 = -60.0;
pub const LEVEL_CEILING_DB: f64 = -5.0;
/// Where the wide reading stops, and what digital silence reads as there.
pub const WIDE_FLOOR_DB: f64 = -100.0;
const ATTACK_MS: f64 = 35.0;
const RELEASE_MS: f64 = 180.0;
/// The analyser's window: the RMS covers the most recent this many samples.
const WINDOW: usize = 1024;
const HIGHPASS_HZ: f64 = 85.0;
const LOWPASS_HZ: f64 = 4000.0;
/// The filters' Q as the JS sets it. Web Audio reads a low- or high-pass Q in dB.
const Q_DB: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// The lowest level at which the microphone counts as sending sound (the ring), on the reader's
/// scale: −68 dBFS, under the meter's zero.
pub const SOUND_MIN_ON_LEVEL: f32 = -14.5;
/// The lowest on-level of "talking": −53.4 dBFS.
pub const TALKING_MIN_ON_LEVEL: f32 = 12.0;

/// A level in dBFS on the reader's 0…100 scale (not clamped).
pub fn level_of_db(db: f64) -> f64 {
    (db - LEVEL_FLOOR_DB) / (LEVEL_CEILING_DB - LEVEL_FLOOR_DB) * 100.0
}

/// The dBFS a level on the reader's scale stands for.
pub fn db_of_level(level: f64) -> f64 {
    LEVEL_FLOOR_DB + level / 100.0 * (LEVEL_CEILING_DB - LEVEL_FLOOR_DB)
}

/// A second-order section with Web Audio's coefficients (the Audio EQ Cookbook, a low- or
/// high-pass Q taken in dB), run in double precision as Chromium runs its biquads.
#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    fn new(highpass: bool, hz: f64, q_db: f64, rate: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * hz / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * 10f64.powf(q_db / 20.0));
        let a0 = 1.0 + alpha;
        let (b0, b1, b2) = if highpass {
            ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0)
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0)
        };
        Biquad {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        if !y.is_finite() {
            // A NaN or an infinity, in this sample or in the state, would stay in the state for
            // good and the level would read nothing ever after: the filter starts again at rest.
            self.x1 = 0.0;
            self.x2 = 0.0;
            self.y1 = 0.0;
            self.y2 = 0.0;
            return 0.0;
        }
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        // Flushed to zero so a long silence never leaves the filter in denormals.
        self.y1 = if y.abs() < 1e-30 { 0.0 } else { y };
        y
    }
}

/// One reading of a level point, on the reader's 0…100 scale.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    /// Smoothed, clamped to 0…100: what the gate decides on and the settings bar shows.
    pub level: f32,
    /// Unsmoothed, clamped to 0…100.
    pub raw: f32,
    /// Smoothed, down to the wide floor (under 0): what "sending sound" (the ring) reads.
    pub wide: f32,
    /// Unsmoothed, down to the wide floor.
    pub wide_raw: f32,
}

impl Reading {
    /// The smoothed level in dBFS (−60 at the bottom of the scale).
    pub fn level_dbfs(&self) -> f32 {
        db_of_level(f64::from(self.level)) as f32
    }

    /// The smoothed wide level in dBFS (down to −100).
    pub fn wide_dbfs(&self) -> f32 {
        db_of_level(f64::from(self.wide)) as f32
    }
}

/// The speech-band level of one point of the chain. Fed every block, read on the decision tick.
pub struct SpeechLevelReader {
    highpass: Biquad,
    lowpass: Biquad,
    /// The last `WINDOW` filtered samples, oldest at `pos`.
    window: [f32; WINDOW],
    pos: usize,
    smoothed: f64,
    wide_smoothed: f64,
    last: Reading,
    last_read_ms: Option<f64>,
}

impl SpeechLevelReader {
    pub fn new(rate: f64) -> Self {
        SpeechLevelReader {
            highpass: Biquad::new(true, HIGHPASS_HZ, Q_DB, rate),
            lowpass: Biquad::new(false, LOWPASS_HZ, Q_DB, rate),
            window: [0.0; WINDOW],
            pos: 0,
            smoothed: 0.0,
            wide_smoothed: 0.0,
            last: Reading::default(),
            last_read_ms: None,
        }
    }

    /// Takes one block of the point's audio into the analyser.
    pub fn push(&mut self, block: &[f32]) {
        debug_assert_eq!(block.len(), BLOCK);
        for &x in block {
            let y = self.lowpass.run(self.highpass.run(f64::from(x)));
            self.window[self.pos] = y as f32;
            self.pos = (self.pos + 1) % WINDOW;
        }
    }

    /// Reads the level at `now_ms`, smoothing over the time since the last read.
    pub fn read(&mut self, now_ms: f64) -> Reading {
        let sum: f64 = self
            .window
            .iter()
            .map(|&v| f64::from(v) * f64::from(v))
            .sum();
        let rms = (sum / WINDOW as f64).sqrt();
        let db = if rms > 0.0 {
            20.0 * rms.log10()
        } else {
            LEVEL_FLOOR_DB
        };
        let raw = level_of_db(db).clamp(0.0, 100.0);
        let wide_db = if rms > 0.0 {
            db.max(WIDE_FLOOR_DB)
        } else {
            WIDE_FLOOR_DB
        };
        let wide_raw = level_of_db(wide_db).min(100.0);
        match self.last_read_ms {
            None => {
                self.smoothed = raw;
                self.wide_smoothed = wide_raw;
            }
            Some(last) => {
                let elapsed = (now_ms - last).max(1.0);
                let tc = if raw > self.smoothed {
                    ATTACK_MS
                } else {
                    RELEASE_MS
                };
                self.smoothed += (raw - self.smoothed) * (1.0 - (-elapsed / tc).exp());
                if self.smoothed < 0.05 {
                    self.smoothed = 0.0;
                }
                let wide_tc = if wide_raw > self.wide_smoothed {
                    ATTACK_MS
                } else {
                    RELEASE_MS
                };
                self.wide_smoothed +=
                    (wide_raw - self.wide_smoothed) * (1.0 - (-elapsed / wide_tc).exp());
            }
        }
        self.last_read_ms = Some(now_ms);
        self.last = Reading {
            level: self.smoothed as f32,
            raw: raw as f32,
            wide: self.wide_smoothed as f32,
            wide_raw: wide_raw as f32,
        };
        self.last
    }

    /// The reading as of the last `read`.
    pub fn last(&self) -> Reading {
        self.last
    }
}

/// Active from the first level at or above the threshold; stays active while the level keeps
/// reaching `threshold − hysteresis`, and for `hold_ms` after the last time it did.
#[derive(Clone, Copy, Debug)]
pub struct LevelActivity {
    hold_ms: f64,
    hysteresis: f32,
    active: bool,
    last_above_ms: f64,
}

impl LevelActivity {
    pub fn new(hold_ms: f64, hysteresis: f32) -> Self {
        LevelActivity {
            hold_ms,
            hysteresis,
            active: false,
            last_above_ms: 0.0,
        }
    }

    pub fn update(&mut self, level: f32, threshold: f32, now_ms: f64) -> bool {
        if !self.active {
            if level >= threshold {
                self.active = true;
                self.last_above_ms = now_ms;
            }
        } else if level >= threshold - self.hysteresis {
            self.last_above_ms = now_ms;
        } else if now_ms - self.last_above_ms >= self.hold_ms {
            self.active = false;
        }
        self.active
    }

    pub fn reset(&mut self) {
        self.active = false;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// The lowest raw level of the last one to two buckets: speech dips to the room's floor between
/// syllables, so the minimum follows the noise and not the voice.
#[derive(Clone, Copy, Debug)]
struct NoiseFloorTracker {
    bucket_ms: f64,
    current: f32,
    previous: f32,
    bucket_started_ms: Option<f64>,
}

impl NoiseFloorTracker {
    fn new(bucket_ms: f64) -> Self {
        NoiseFloorTracker {
            bucket_ms,
            current: f32::INFINITY,
            previous: f32::INFINITY,
            bucket_started_ms: None,
        }
    }

    fn update(&mut self, raw: f32, now_ms: f64) -> f32 {
        match self.bucket_started_ms {
            None => self.bucket_started_ms = Some(now_ms),
            Some(started) if now_ms - started >= self.bucket_ms => {
                self.previous = self.current;
                self.current = f32::INFINITY;
                self.bucket_started_ms = Some(now_ms);
            }
            Some(_) => {}
        }
        if raw < self.current {
            self.current = raw;
        }
        self.current.min(self.previous)
    }
}

/// "Sending sound", the ring shown to others: the output's wide level reaches the lowest level a
/// listener can hear. No noise floor on purpose: noise that is sent counts, and the gate and the
/// suppressor are what stop it being sent. No release band: noise resting just under the level
/// would stay dark until the first word and lit ever after.
#[derive(Clone, Copy, Debug)]
pub struct SoundActivity {
    threshold: f32,
    activity: LevelActivity,
}

impl Default for SoundActivity {
    fn default() -> Self {
        SoundActivity {
            threshold: SOUND_MIN_ON_LEVEL,
            activity: LevelActivity::new(250.0, 0.0),
        }
    }
}

impl SoundActivity {
    pub fn update(&mut self, wide_level: f32, now_ms: f64) -> bool {
        self.activity.update(wide_level, self.threshold, now_ms)
    }

    pub fn is_active(&self) -> bool {
        self.activity.is_active()
    }
}

/// "Talking" (the muted warning, auto-idle): standing clear of the noise floor, not clearing a
/// fixed level, since a fixed level latches on any microphone whose noise rests near it.
#[derive(Clone, Copy, Debug)]
pub struct SpeakingActivity {
    threshold: f32,
    floor_margin: f32,
    floor_cap: f32,
    activity: LevelActivity,
    floor: NoiseFloorTracker,
}

impl Default for SpeakingActivity {
    fn default() -> Self {
        SpeakingActivity {
            threshold: TALKING_MIN_ON_LEVEL,
            floor_margin: 10.0,
            floor_cap: 30.0,
            activity: LevelActivity::new(250.0, 3.0),
            floor: NoiseFloorTracker::new(1500.0),
        }
    }
}

impl SpeakingActivity {
    /// `level` is the smoothed reading, `raw` the unsmoothed one.
    pub fn update(&mut self, level: f32, raw: f32, now_ms: f64) -> bool {
        let floor = self.floor.update(raw, now_ms).min(self.floor_cap);
        self.activity
            .update(level, self.threshold.max(floor + self.floor_margin), now_ms)
    }

    pub fn is_active(&self) -> bool {
        self.activity.is_active()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: f32, hz: f32, blocks: usize) -> Vec<f32> {
        (0..blocks * BLOCK)
            .map(|i| amplitude * (2.0 * std::f32::consts::PI * hz * i as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn the_scale_maps_minus_60_and_minus_5_dbfs_to_0_and_100() {
        assert!((level_of_db(-60.0)).abs() < 1e-9);
        assert!((level_of_db(-5.0) - 100.0).abs() < 1e-9);
        // The gate's default threshold of 15 is −51.75 dBFS; the ring's −14.5 is about −68.
        assert!((db_of_level(15.0) + 51.75).abs() < 1e-9);
        assert!((db_of_level(f64::from(SOUND_MIN_ON_LEVEL)) + 67.975).abs() < 1e-9);
    }

    #[test]
    fn a_1_khz_tone_reads_its_rms_and_a_tone_outside_the_band_reads_far_lower() {
        let mut reader = SpeechLevelReader::new(48_000.0);
        // −20 dBFS RMS = 0.1 × √2 peak.
        for block in tone(0.1 * std::f32::consts::SQRT_2, 1000.0, 20).chunks(BLOCK) {
            reader.push(block);
        }
        let r = reader.read(0.0);
        // A low-pass Q of 0.707 dB is 1.085: a slight resonance, +0.35 dB at 1 kHz, as the
        // Electron client reads it too.
        assert!((r.level_dbfs() + 19.65).abs() < 0.1, "{}", r.level_dbfs());
        let mut reader = SpeechLevelReader::new(48_000.0);
        for block in tone(0.1 * std::f32::consts::SQRT_2, 30.0, 20).chunks(BLOCK) {
            reader.push(block);
        }
        // The 85 Hz high-pass takes 17.5 dB off 30 Hz.
        assert!(reader.read(0.0).wide_dbfs() < -36.0);
    }

    #[test]
    fn a_reader_fed_a_nan_or_an_infinity_reads_the_audio_after_it() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut reader = SpeechLevelReader::new(48_000.0);
            let mut spoiled = tone(0.1 * std::f32::consts::SQRT_2, 1000.0, 1);
            spoiled[7] = bad;
            reader.push(&spoiled);
            for block in tone(0.1 * std::f32::consts::SQRT_2, 1000.0, 10).chunks(BLOCK) {
                reader.push(block);
            }
            let r = reader.read(0.0);
            assert!((r.level_dbfs() + 19.65).abs() < 0.1, "{bad}: {r:?}");
        }
    }

    #[test]
    fn silence_reads_zero_and_the_wide_floor() {
        let mut reader = SpeechLevelReader::new(48_000.0);
        reader.push(&[0.0; BLOCK]);
        let r = reader.read(0.0);
        assert_eq!(r.level, 0.0);
        assert!((r.wide_dbfs() + 100.0).abs() < 1e-3);
    }

    #[test]
    fn smoothing_rises_with_the_attack_and_falls_with_the_release() {
        let mut reader = SpeechLevelReader::new(48_000.0);
        reader.push(&[0.0; BLOCK]);
        reader.read(0.0);
        let loud = tone(0.5, 1000.0, 4);
        for block in loud.chunks(BLOCK) {
            reader.push(block);
        }
        let up = reader.read(40.0);
        // One 40 ms step of a 35 ms attack covers 1 − e^(−40/35) = 68 % of the way.
        assert!((up.level / up.raw - 0.681).abs() < 0.01, "{up:?}");
        for _ in 0..4 {
            reader.push(&[0.0; BLOCK]);
        }
        let down = reader.read(80.0);
        // And of a 180 ms release, 20 %.
        assert!(
            (down.level / up.level - (-40.0f32 / 180.0).exp()).abs() < 0.01,
            "{down:?}"
        );
    }

    #[test]
    fn activity_holds_past_the_last_level_above_and_hysteresis_keeps_it() {
        let mut a = LevelActivity::new(200.0, 0.0);
        assert!(!a.update(14.9, 15.0, 0.0));
        assert!(a.update(15.0, 15.0, 40.0));
        assert!(a.update(10.0, 15.0, 80.0));
        assert!(a.update(10.0, 15.0, 200.0));
        assert!(!a.update(10.0, 15.0, 240.0));
        let mut h = LevelActivity::new(250.0, 3.0);
        assert!(h.update(12.0, 12.0, 0.0));
        assert!(h.update(9.0, 12.0, 300.0));
        assert!(!h.update(8.9, 12.0, 560.0));
    }

    #[test]
    fn talking_needs_to_stand_ten_clear_of_the_noise_floor() {
        let mut t = SpeakingActivity::default();
        // Noise resting at 25: talking needs 35.
        let mut now = 0.0;
        for _ in 0..80 {
            assert!(!t.update(30.0, 25.0, now));
            now += 40.0;
        }
        assert!(t.update(36.0, 36.0, now));
        // The floor is capped at 30: noise at 50 still lets 40 count.
        let mut t = SpeakingActivity::default();
        assert!(t.update(40.0, 50.0, 0.0));
    }

    #[test]
    fn sound_lights_on_quiet_steady_noise_and_has_no_floor() {
        let mut s = SoundActivity::default();
        assert!(!s.update(-15.0, 0.0));
        assert!(s.update(-14.0, 40.0));
        for k in 2..100 {
            assert!(s.update(-14.0, f64::from(k) * 40.0));
        }
    }
}
