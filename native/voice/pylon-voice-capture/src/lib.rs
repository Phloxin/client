//! The microphone's processing, as one object with no I/O: what Chromium does for the Electron
//! client (echo cancellation, gain control) and what the client does itself (RNNoise, the gate,
//! the level readings and the speaking decisions), between the capture and the encoder.
//!
//! In order, per 10 ms block of 48 kHz mono:
//!
//! 1. high-pass filter and echo cancellation (sonora's AEC3), fed the far-end reference by its
//!    play time against the block's capture time (`echo`);
//! 2. noise suppression: RNNoise (`nnnoiseless`), or WebRTC's own suppressor (sonora's, at the
//!    level Chromium runs it) when RNNoise is off and "standard" is on;
//! 3. gain control (sonora's AGC2, adaptive digital);
//! 4. the microphone gain;
//! 5. the gate, deciding on the speech-band level read just before it (`gate`, `level`).
//!
//! Each of the first three is switched on and off at run time with a crossfade (`switch`), the
//! gain and the gate with a ramp.
//!
//! Hi-Fi Voice is stereo: `process_stereo` takes a block of 480 interleaved stereo frames, runs
//! none of the speech processing (as the Electron client runs none under Hi-Fi), and applies the
//! microphone gain and the gate to both channels with one gain, so the image does not move; the
//! levels are read on the two channels' mean. The levels are read where the Electron client reads them: at
//! the input, before the gate ("level": the gate's decision and the settings bar) and at the
//! output (the ring shown to others, "talking"), every 40 ms of audio as its shared ticker does.
//!
//! Bad input costs a block at most. A NaN or an infinity from the microphone or in the reference
//! is replaced with silence before any stage sees it: each stage keeps state from block to block,
//! and one such sample would stay in it for the rest of the call (in RNNoise's FFT it is undefined
//! behaviour). A stage that fails on a block (an error, or an output that is not finite) passes
//! its input through unchanged for that block. Both are counted (`ChainCounts`).
//!
//! Real time: everything is allocated by `MicChain::new`. Pushing a reference block, processing
//! a block and changing the settings allocate nothing, take no lock, make no system call and log
//! nothing; the work per block is bounded (at most `REFERENCE_SLOTS` reference blocks fed with
//! one microphone block). Two things happen once, inside the libraries: RNNoise's FFT plans are
//! made on the first block a thread runs it (`easyfft` caches them per thread, and keeps them),
//! and AEC3 frees its initial comfort-noise estimate after its first 4 s of audio, as WebRTC does.

mod drift;
mod echo;
mod gate;
mod level;
mod ptt;
mod settings;
mod switch;

use std::time::Instant;

use nnnoiseless::DenoiseState;
use sonora::config::{
    AdaptiveDigital, FixedDigital, GainController2, MaxProcessingRate, NoiseSuppression as Ns,
    NoiseSuppressionLevel, Pipeline,
};
use sonora::{AudioProcessing, Config, StreamConfig};

pub use echo::{EchoFacts, REFERENCE_LEAD, REFERENCE_SLOTS, ReferenceCounts};
pub use gate::DEFAULT_GATE_THRESHOLD;
pub use level::{
    LevelActivity, Reading, SOUND_MIN_ON_LEVEL, SoundActivity, SpeakingActivity, SpeechLevelReader,
    TALKING_MIN_ON_LEVEL, db_of_level, level_of_db,
};
pub use ptt::{InputMode, PTT_RAMP_MS, PTT_RELEASE_HOLD_MS, PttGate};
pub use settings::{NoiseSuppression, Profile, Settings, Stages};
pub use switch::StageState;

use drift::DriftEstimator;
use gate::{Gate, Ramp};
use switch::Switch;

/// The level Chromium runs WebRTC's suppressor at for the `noiseSuppression` constraint.
const STANDARD_NS_LEVEL: NoiseSuppressionLevel = NoiseSuppressionLevel::High;

/// The chain's sample rate.
pub const RATE: u32 = 48_000;
/// Samples in one block: 10 ms.
pub const BLOCK: usize = 480;
/// Blocks between two readings of the levels and decisions: 40 ms, the Electron client's tick.
pub const TICK_BLOCKS: u64 = 4;
/// The microphone gain moves to a new value over one block.
const GAIN_RAMP_SAMPLES: u32 = BLOCK as u32;
/// RNNoise takes 16-bit scaled samples.
const I16_SCALE: f32 = 32_768.0;

/// Where each stage stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageStates {
    pub echo_cancellation: StageState,
    pub noise_suppression: StageState,
    pub standard_noise_suppression: StageState,
    pub gain_control: StageState,
    pub gate: StageState,
}

/// What one block came to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockFacts {
    /// The gate lets the audio through (always, with the gate off).
    pub gate_open: bool,
    /// The gate's gain over this block's end, 0 to 1.
    pub gate_gain: f32,
    /// The speech-band readings, as of the last tick: the capture as it came in, the gate's
    /// input, and what is sent.
    pub input: Reading,
    pub level: Reading,
    pub output: Reading,
    /// This block's RMS, dBFS (−inf for digital silence): as captured, and as sent.
    pub input_dbfs: f32,
    pub output_dbfs: f32,
    /// Sending sound: the speaking state shown to others (the ring).
    pub sound: bool,
    /// Talking: standing clear of the noise floor (the muted warning, auto-idle).
    pub talking: bool,
    /// RNNoise's voice probability for this block, 0 to 1, while it runs.
    pub voice_probability: Option<f32>,
    /// The canceller's facts, while it runs.
    pub echo: Option<EchoFacts>,
    /// The output's clock against the microphone's, ppm (positive: the output runs fast), from
    /// the two streams' time stamps over the last 60 s, once 20 s of both are in.
    pub drift_ppm: Option<f32>,
    /// A tick ended with this block: the readings and decisions are new.
    pub tick: bool,
}

fn rms_dbfs(block: &[f32]) -> f32 {
    let sum: f32 = block.iter().map(|v| v * v).sum();
    10.0 * (sum / block.len() as f32).log10()
}

fn gain_of_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Replaces each NaN or infinity in `samples` with silence. Returns how many there were.
pub(crate) fn clean(samples: &mut [f32]) -> u64 {
    let mut replaced = 0;
    for s in samples.iter_mut() {
        if !s.is_finite() {
            *s = 0.0;
            replaced += 1;
        }
    }
    replaced
}

fn all_finite(samples: &[f32]) -> bool {
    samples.iter().all(|s| s.is_finite())
}

/// What the chain cleaned and which stages failed, since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChainCounts {
    /// Microphone samples that were NaN or infinite, replaced with silence before any stage.
    pub input_non_finite: u64,
    /// Reference samples that were NaN or infinite, replaced with silence as they were queued.
    pub reference_non_finite: u64,
    /// Samples that were not finite after the microphone gain, replaced with silence there: a
    /// gain that is not finite itself (a failing stage is caught before, as a failure).
    pub output_non_finite: u64,
    /// Blocks in which a stage returned an error or an output that was not finite: its input
    /// went on unchanged for that block.
    pub echo_failures: u64,
    pub noise_failures: u64,
    pub standard_noise_failures: u64,
    pub gain_control_failures: u64,
}

/// The microphone chain.
pub struct MicChain {
    settings: Settings,
    echo: Switch,
    canceller: echo::EchoCanceller,
    drift: Box<DriftEstimator>,
    noise: Switch,
    denoise: Box<DenoiseState<'static>>,
    standard: Switch,
    standard_apm: Box<AudioProcessing>,
    agc: Switch,
    agc_apm: Box<AudioProcessing>,
    gain: Ramp,
    gate_on: bool,
    gate: Gate,
    input_reader: Box<SpeechLevelReader>,
    level_reader: Box<SpeechLevelReader>,
    output_reader: Box<SpeechLevelReader>,
    sound: SoundActivity,
    talking: SpeakingActivity,
    blocks: u64,
    counts: ChainCounts,
    dry: Box<[f32; BLOCK]>,
    wet: Box<[f32; BLOCK]>,
    scaled: Box<[f32; BLOCK]>,
    /// A stereo block folded to mono, for the readers.
    folded: Box<[f32; BLOCK]>,
    /// The last block was stereo: the speech stages were stopped for it.
    stereo: bool,
}

impl MicChain {
    /// Everything the chain will ever need is allocated here.
    pub fn new(settings: Settings) -> Self {
        let stages = settings.stages();
        let agc_config = Config {
            gain_controller2: Some(GainController2 {
                // Chromium also lets AGC2 move the OS's microphone volume; this chain never
                // touches the OS.
                input_volume_controller: false,
                adaptive_digital: Some(AdaptiveDigital::default()),
                fixed_digital: FixedDigital::default(),
            }),
            pipeline: Pipeline {
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                ..Default::default()
            },
            ..Default::default()
        };
        let agc_apm = Box::new(
            AudioProcessing::builder()
                .config(agc_config)
                .capture_config(StreamConfig::new(RATE, 1))
                .render_config(StreamConfig::new(RATE, 1))
                .build(),
        );
        // WebRTC's suppressor alone in an APM of its own, as the gain control has one: switched
        // in and out like the other stages, its state kept while it is off.
        let standard_apm = Box::new(
            AudioProcessing::builder()
                .config(Config {
                    noise_suppression: Some(Ns {
                        level: STANDARD_NS_LEVEL,
                        ..Default::default()
                    }),
                    pipeline: Pipeline {
                        maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .capture_config(StreamConfig::new(RATE, 1))
                .render_config(StreamConfig::new(RATE, 1))
                .build(),
        );
        let gate = if stages.gate {
            Gate::default()
        } else {
            Gate::passing()
        };
        MicChain {
            settings,
            echo: Switch::new(stages.echo_cancellation),
            canceller: echo::EchoCanceller::new(),
            drift: Box::new(DriftEstimator::new()),
            noise: Switch::new(stages.noise_suppression),
            denoise: DenoiseState::new(),
            standard: Switch::new(stages.standard_noise_suppression),
            standard_apm,
            agc: Switch::new(stages.gain_control),
            agc_apm,
            gain: Ramp::new(gain_of_db(settings.mic_gain_db)),
            gate_on: stages.gate,
            gate,
            input_reader: Box::new(SpeechLevelReader::new(f64::from(RATE))),
            level_reader: Box::new(SpeechLevelReader::new(f64::from(RATE))),
            output_reader: Box::new(SpeechLevelReader::new(f64::from(RATE))),
            sound: SoundActivity::default(),
            talking: SpeakingActivity::default(),
            blocks: 0,
            counts: ChainCounts::default(),
            dry: Box::new([0.0; BLOCK]),
            wet: Box::new([0.0; BLOCK]),
            scaled: Box::new([0.0; BLOCK]),
            folded: Box::new([0.0; BLOCK]),
            stereo: false,
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings
    }

    /// Takes new settings from the next block on: stages switched fade in or out, the gain
    /// ramps, the threshold applies at the next tick.
    pub fn set_settings(&mut self, settings: Settings) {
        let stages = settings.stages();
        self.echo.set(stages.echo_cancellation);
        self.noise.set(stages.noise_suppression);
        self.standard.set(stages.standard_noise_suppression);
        self.agc.set(stages.gain_control);
        if settings.mic_gain_db != self.settings.mic_gain_db {
            self.gain
                .to(gain_of_db(settings.mic_gain_db), GAIN_RAMP_SAMPLES);
        }
        if stages.gate != self.gate_on {
            self.gate_on = stages.gate;
            if stages.gate {
                self.gate.restart();
                // Decided at once on the latest level, so switching the gate on while talking
                // does not close it for a tick.
                self.gate.update(
                    self.level_reader.last().level,
                    settings.gate_threshold,
                    self.now_ms(),
                );
            } else {
                self.gate.release();
            }
        }
        self.settings = settings;
    }

    pub fn stage_states(&self) -> StageStates {
        StageStates {
            echo_cancellation: self.echo.state(),
            noise_suppression: self.noise.state(),
            standard_noise_suppression: self.standard.state(),
            gain_control: self.agc.state(),
            gate: if self.gate_on {
                StageState::On
            } else {
                StageState::Off
            },
        }
    }

    /// One block of the far end: what reaches the loudspeaker from `play_time` on. Thrown away
    /// at the next block while the canceller is off.
    pub fn push_reference(&mut self, samples: &[f32; BLOCK], play_time: Instant) {
        self.drift.reference(play_time);
        self.counts.reference_non_finite += self.canceller.push(samples, play_time);
    }

    /// The output or the microphone moved to another device, or reopened: the reference queued
    /// so far and the drift windows belong to the devices before. Both start afresh; the
    /// canceller's, the suppressor's and the gain control's state stays. Allocates nothing.
    pub fn restart_alignment(&mut self) {
        self.canceller.restart();
        *self.drift = DriftEstimator::new();
    }

    /// The input was lost: the speech-band readings and the two speaking decisions start again
    /// from silence, so neither a hold nor a smoothed level from before the loss is carried into
    /// the next device's first blocks. Allocates nothing.
    pub fn restart_readings(&mut self) {
        *self.input_reader = SpeechLevelReader::new(f64::from(RATE));
        *self.level_reader = SpeechLevelReader::new(f64::from(RATE));
        *self.output_reader = SpeechLevelReader::new(f64::from(RATE));
        self.sound = SoundActivity::default();
        self.talking = SpeakingActivity::default();
    }

    /// What became of the reference so far.
    pub fn reference_counts(&self) -> ReferenceCounts {
        self.canceller.counts
    }

    /// What the chain cleaned, and its stages' failures, so far.
    pub fn counts(&self) -> ChainCounts {
        self.counts
    }

    /// Reference blocks waiting for their microphone block.
    pub fn reference_queued(&self) -> usize {
        self.canceller.queued()
    }

    /// The sample clock in ms at the end of the blocks processed so far.
    fn now_ms(&self) -> f64 {
        self.blocks as f64 * 10.0
    }

    /// Processes one block of the microphone in place, captured from `capture_time` on.
    pub fn process(&mut self, block: &mut [f32; BLOCK], capture_time: Instant) -> BlockFacts {
        if std::mem::take(&mut self.stereo) {
            // Back from stereo: the stages the settings run start again, faded in.
            let stages = self.settings.stages();
            self.echo.set(stages.echo_cancellation);
            self.noise.set(stages.noise_suppression);
            self.standard.set(stages.standard_noise_suppression);
            self.agc.set(stages.gain_control);
        }
        self.counts.input_non_finite += clean(block);
        let input_dbfs = rms_dbfs(block);
        self.drift.microphone(capture_time);
        self.input_reader.push(block);

        // 1. High-pass and echo cancellation.
        let mut echo = None;
        if self.echo.running() {
            let (facts, cancelled) = self.canceller.process(block, &mut self.wet, capture_time);
            if !cancelled || !all_finite(self.wet.as_slice()) {
                self.counts.echo_failures += 1;
                self.wet.copy_from_slice(block);
            }
            echo = Some(facts);
            self.echo.mix(block, &self.wet);
        } else {
            self.canceller.discard();
        }

        // 2. Noise suppression.
        let mut voice_probability = None;
        if self.noise.running() {
            for (s, &v) in self.scaled.iter_mut().zip(block.iter()) {
                *s = v * I16_SCALE;
            }
            let vad = self
                .denoise
                .process_frame(self.wet.as_mut_slice(), self.scaled.as_slice());
            for w in self.wet.iter_mut() {
                *w /= I16_SCALE;
            }
            if vad.is_finite() && all_finite(self.wet.as_slice()) {
                voice_probability = Some(vad);
            } else {
                self.counts.noise_failures += 1;
                self.wet.copy_from_slice(block);
            }
            self.noise.mix(block, &self.wet);
        }
        if self.standard.running() {
            self.dry.copy_from_slice(block);
            let suppressed = self
                .standard_apm
                .process_capture_f32(&[&self.dry[..]], &mut [&mut self.wet[..]])
                .is_ok();
            if !suppressed || !all_finite(self.wet.as_slice()) {
                self.counts.standard_noise_failures += 1;
                self.wet.copy_from_slice(self.dry.as_slice());
            }
            self.standard.mix(block, &self.wet);
        }

        // 3. Gain control.
        if self.agc.running() {
            self.dry.copy_from_slice(block);
            let controlled = self
                .agc_apm
                .process_capture_f32(&[&self.dry[..]], &mut [&mut self.wet[..]])
                .is_ok();
            if !controlled || !all_finite(self.wet.as_slice()) {
                // The output buffer would still hold an earlier block.
                self.counts.gain_control_failures += 1;
                self.wet.copy_from_slice(self.dry.as_slice());
            }
            self.agc.mix(block, &self.wet);
        }

        // 4. The microphone gain. Every stage's output is finite by now; a gain that is not would
        // make it otherwise. The gate's gain is 0 to 1, so what is finite here leaves finite.
        self.gain.apply(block);
        self.counts.output_non_finite += clean(block);

        // 5. The gate, on the level just before it.
        self.level_reader.push(block);
        self.gate.apply(block);
        self.output_reader.push(block);
        let output_dbfs = rms_dbfs(block);
        self.finish_block(input_dbfs, output_dbfs, voice_probability, echo)
    }

    /// Processes one block of Hi-Fi Voice in place: 480 interleaved stereo frames, captured from
    /// `capture_time` on. No speech processing runs (a stage still running is stopped at once and
    /// the reference is thrown away); the microphone gain and the gate act on both channels with
    /// one gain; the levels are read on the channels' mean.
    pub fn process_stereo(
        &mut self,
        block: &mut [f32; 2 * BLOCK],
        capture_time: Instant,
    ) -> BlockFacts {
        self.counts.input_non_finite += clean(block);
        let input_dbfs = rms_dbfs(block);
        self.drift.microphone(capture_time);
        self.fold(block);
        self.input_reader.push(self.folded.as_slice());
        for stage in [
            &mut self.echo,
            &mut self.noise,
            &mut self.standard,
            &mut self.agc,
        ] {
            stage.force_off();
        }
        self.stereo = true;
        self.canceller.discard();
        self.gain.apply_frames(block, 2);
        self.counts.output_non_finite += clean(block);
        self.fold(block);
        self.level_reader.push(self.folded.as_slice());
        self.gate.apply_frames(block, 2);
        self.fold(block);
        self.output_reader.push(self.folded.as_slice());
        let output_dbfs = rms_dbfs(block);
        self.finish_block(input_dbfs, output_dbfs, None, None)
    }

    /// The mean of a stereo block's two channels into `folded`.
    fn fold(&mut self, block: &[f32; 2 * BLOCK]) {
        for (m, pair) in self.folded.iter_mut().zip(block.as_chunks::<2>().0) {
            *m = (pair[0] + pair[1]) * 0.5;
        }
    }

    /// The block counted, the readings and decisions renewed on a tick, and the block's facts.
    fn finish_block(
        &mut self,
        input_dbfs: f32,
        output_dbfs: f32,
        voice_probability: Option<f32>,
        echo: Option<EchoFacts>,
    ) -> BlockFacts {
        self.blocks += 1;
        let tick = (self.blocks - 1).is_multiple_of(TICK_BLOCKS);
        if tick {
            let now = self.now_ms();
            self.input_reader.read(now);
            let level = self.level_reader.read(now);
            if self.gate_on {
                self.gate
                    .update(level.level, self.settings.gate_threshold, now);
            }
            let output = self.output_reader.read(now);
            self.sound.update(output.wide, now);
            self.talking.update(output.level, output.raw, now);
        }

        BlockFacts {
            gate_open: !self.gate_on || self.gate.is_open(),
            gate_gain: self.gate.gain(),
            input: self.input_reader.last(),
            level: self.level_reader.last(),
            output: self.output_reader.last(),
            input_dbfs,
            output_dbfs,
            sound: self.sound.is_active(),
            talking: self.talking.is_active(),
            voice_probability,
            echo,
            drift_ppm: self.drift.ppm(),
            tick,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// An APM set up for a rate it does not take (7.9 kHz): it refuses each block with an error.
    /// sonora copies the input to the output when it does; a library that left the output as it
    /// was would be caught the same way.
    fn refusing_apm() -> Box<AudioProcessing> {
        Box::new(
            AudioProcessing::builder()
                .capture_config(StreamConfig::new(7_900, 1))
                .render_config(StreamConfig::new(7_900, 1))
                .build(),
        )
    }

    #[test]
    fn mic_chain_keeps_large_processing_state_off_the_stack() {
        let chain_size = std::mem::size_of::<MicChain>();
        let apm_size = std::mem::size_of::<AudioProcessing>();
        eprintln!(
            "size_of::<AudioProcessing>() = {apm_size}, size_of::<MicChain>() = {chain_size}"
        );
        assert!(
            chain_size <= 4_096,
            "MicChain should heap-allocate APM instances and scratch blocks: got {chain_size} bytes"
        );
    }

    fn tone(n: u64, amplitude: f32) -> [f32; BLOCK] {
        let mut block = [0.0f32; BLOCK];
        for (i, s) in block.iter_mut().enumerate() {
            *s = amplitude * ((n as usize * BLOCK + i) as f32 * 0.05).sin();
        }
        block
    }

    #[test]
    fn a_stage_that_fails_on_a_block_passes_its_input_through_and_is_counted() {
        for echo in [true, false] {
            let mut chain = MicChain::new(Settings {
                echo_cancellation: echo,
                gain_control: !echo,
                noise_suppression: false,
                ..Settings::default()
            });
            let t0 = Instant::now();
            let at = |n: u64| t0 + Duration::from_millis(10 * n);
            // A loud tone first, so the stage's output buffer holds something of its own.
            for n in 0..50 {
                chain.push_reference(&[0.0; BLOCK], at(n));
                chain.process(&mut tone(n, 0.5), at(n));
            }
            if echo {
                chain.canceller.refuse_capture();
            } else {
                chain.agc_apm = refusing_apm();
            }
            for n in 50..53 {
                let mut block = tone(n, 0.01);
                let input = block;
                chain.push_reference(&[0.0; BLOCK], at(n));
                chain.process(&mut block, at(n));
                assert_eq!(block, input, "echo {echo}: block {n} as it came");
            }
            let counts = chain.counts();
            let failures = if echo {
                counts.echo_failures
            } else {
                counts.gain_control_failures
            };
            assert_eq!(failures, 3, "echo {echo}: {counts:?}");
        }
    }

    /// A Bluetooth output (each block plays 200 ms after it is handed over) gives way to speakers
    /// (20 ms): the reference counts before the change, after it, and the blocks queued at it.
    fn bluetooth_then_speakers(restart: bool) -> (ReferenceCounts, ReferenceCounts, usize) {
        let mut chain = MicChain::new(Settings {
            echo_cancellation: true,
            noise_suppression: false,
            ..Settings::default()
        });
        let t0 = Instant::now();
        let at = |n: u64| t0 + Duration::from_millis(10 * n);
        for n in 0..100 {
            chain.push_reference(&tone(n, 0.1), at(n) + Duration::from_millis(200));
            chain.process(&mut tone(n, 0.01), at(n));
        }
        let queued = chain.reference_queued();
        let before = chain.reference_counts();
        if restart {
            chain.restart_alignment();
        }
        for n in 100..200 {
            chain.push_reference(&tone(n, 0.1), at(n) + Duration::from_millis(20));
            chain.process(&mut tone(n, 0.01), at(n));
        }
        (before, chain.reference_counts(), queued)
    }

    #[test]
    fn after_a_device_change_no_block_stamped_for_the_old_output_is_fed_and_none_for_the_new_is_late()
     {
        let (before, after, queued) = bluetooth_then_speakers(true);
        // The blocks stamped up to 200 ms ahead were waiting.
        assert!(queued >= 14, "{queued} queued");
        assert_eq!(before.late, 0);
        // Thrown away, not fed; and every block of the new output fed with its own microphone
        // block, none late.
        assert_eq!((after.restarts, after.dropped_restart), (1, queued as u64));
        assert_eq!(after.fed - before.fed, 100);
        assert_eq!(after.late, 0);

        // Untold, the old output's blocks hold the head of the queue: they are fed when their
        // stamps come due, though nothing played them, and the new output's blocks behind them are
        // late by then.
        let (before, untold, queued) = bluetooth_then_speakers(false);
        assert_eq!(untold.restarts, 0);
        assert!(untold.late >= 10, "{untold:?}");
        assert_eq!(
            untold.fed - before.fed,
            100 - untold.late + queued as u64,
            "{untold:?}"
        );
    }

    #[test]
    fn an_alignment_restart_starts_the_drift_afresh_and_keeps_every_stage_as_it_was() {
        let settings = Settings {
            echo_cancellation: true,
            noise_suppression: true,
            gain_control: true,
            ..Settings::default()
        };
        let (mut told, mut untold) = (MicChain::new(settings), MicChain::new(settings));
        let t0 = Instant::now();
        let at = |n: u64| t0 + Duration::from_millis(10 * n);
        // The reference stamped as it is captured: each block is fed with its own microphone
        // block, and nothing waits in the queue between blocks.
        let step = |chain: &mut MicChain, n: u64| {
            chain.push_reference(&tone(n, 0.2), at(n));
            let mut block = tone(n * 7 + 3, 0.05);
            let facts = chain.process(&mut block, at(n));
            (block, facts)
        };
        let mut last = None;
        for n in 0..2_500 {
            step(&mut told, n);
            last = Some(step(&mut untold, n).1);
        }
        // 25 s in: the drift is read.
        assert!(last.unwrap().drift_ppm.is_some());
        assert_eq!(told.reference_queued(), 0);
        told.restart_alignment();
        for n in 2_500..2_700 {
            let (a, facts_a) = step(&mut told, n);
            let (b, facts_b) = step(&mut untold, n);
            // The drift begins again from nothing.
            assert_eq!(facts_a.drift_ppm, None, "block {n}");
            assert!(facts_b.drift_ppm.is_some());
            // The canceller's, suppressor's and gain control's state went on: the output is the
            // same to the bit, as are the canceller's figures.
            assert_eq!(a, b, "block {n}");
            assert_eq!(facts_a.echo, facts_b.echo, "block {n}");
            assert_eq!(
                facts_a.voice_probability, facts_b.voice_probability,
                "block {n}"
            );
        }
        assert_eq!(told.stage_states(), untold.stage_states());
        assert_eq!(told.reference_counts().dropped_restart, 0);
    }
}
