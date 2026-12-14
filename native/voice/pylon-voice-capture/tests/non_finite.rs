// A capture driver, a resampler or a reference that hands over one NaN or infinity must cost one
// block at most: the stages keep state from block to block (filters, the canceller's model,
// RNNoise's network, the level readers' biquads), so one such sample left in would poison them,
// and with them the output, the levels and the gate, for the rest of the call.

use std::time::{Duration, Instant};

use pylon_voice_capture::{BLOCK, BlockFacts, MicChain, Settings};

/// A 382 Hz tone at about −23 dBFS RMS: well inside the speech band, well over the gate.
fn tone(n: u64) -> [f32; BLOCK] {
    let mut block = [0.0f32; BLOCK];
    for (i, s) in block.iter_mut().enumerate() {
        *s = 0.1 * ((n as usize * BLOCK + i) as f32 * 0.05).sin();
    }
    block
}

struct Rig {
    chain: MicChain,
    t0: Instant,
    n: u64,
}

impl Rig {
    fn new(settings: Settings) -> Self {
        Rig {
            chain: MicChain::new(settings),
            t0: Instant::now(),
            n: 0,
        }
    }

    /// One block of the tone, `mic` and `reference` given the chance to spoil what goes in.
    /// Whether every output sample is finite, and the block's facts.
    fn block(
        &mut self,
        mic: impl Fn(&mut [f32; BLOCK]),
        reference: impl Fn(&mut [f32; BLOCK]),
    ) -> (bool, BlockFacts) {
        let mut block = tone(self.n);
        mic(&mut block);
        let capture = self.t0 + Duration::from_millis(10 * self.n);
        let mut far = [0.0f32; BLOCK];
        reference(&mut far);
        self.chain
            .push_reference(&far, capture + Duration::from_millis(20));
        let facts = self.chain.process(&mut block, capture);
        self.n += 1;
        (block.iter().all(|s| s.is_finite()), facts)
    }
}

fn clean(_: &mut [f32; BLOCK]) {}

fn settings() -> [(&'static str, Settings); 6] {
    let none = Settings {
        noise_suppression: false,
        ..Settings::default()
    };
    [
        ("noise suppression (the default)", Settings::default()),
        (
            "echo cancellation",
            Settings {
                echo_cancellation: true,
                ..none
            },
        ),
        (
            "gain control",
            Settings {
                gain_control: true,
                ..none
            },
        ),
        ("gate", Settings { gate: true, ..none }),
        ("nothing", none),
        (
            "everything",
            Settings {
                echo_cancellation: true,
                noise_suppression: true,
                gain_control: true,
                gate: true,
                ..Settings::default()
            },
        ),
    ]
}

/// Two seconds of the tone, one spoiled block, five seconds more: nothing but finite samples come
/// out, and the levels and the gate read the tone again.
fn spoiled_once(
    name: &str,
    settings: Settings,
    mic: impl Fn(&mut [f32; BLOCK]),
    reference: impl Fn(&mut [f32; BLOCK]),
) -> MicChain {
    let mut rig = Rig::new(settings);
    for _ in 0..200 {
        assert!(rig.block(clean, clean).0, "{name}: before");
    }
    let (finite, _) = rig.block(mic, reference);
    assert!(finite, "{name}: the spoiled block itself");
    let mut last = BlockFacts::default();
    for k in 0..500 {
        let (finite, facts) = rig.block(clean, clean);
        assert!(finite, "{name}: block {k} after");
        last = facts;
    }
    eprintln!(
        "{name}: input {:.1} level {:.1} output {:.1} gate {}",
        last.input.level, last.level.level, last.output.level, last.gate_open
    );
    // The tone reads about 67 on the 0…100 scale (less after the suppressor, more after gain
    // control); a reader poisoned for good reads 0.
    for (point, level) in [
        ("input", last.input.level),
        ("gate input", last.level.level),
        ("output", last.output.level),
    ] {
        assert!(level > 40.0, "{name}: the {point} level reads {level}");
    }
    assert!(last.gate_open, "{name}: the gate never opens again");
    assert!(last.sound, "{name}: the ring never lights again");
    rig.chain
}

#[test]
fn one_nan_or_infinite_microphone_sample_costs_one_block_at_most() {
    for (name, settings) in settings() {
        for (what, value) in [
            ("NaN", f32::NAN),
            ("+inf", f32::INFINITY),
            ("-inf", f32::NEG_INFINITY),
        ] {
            let chain = spoiled_once(
                &format!("{name}, {what}"),
                settings,
                |b| b[100] = value,
                clean,
            );
            let counts = chain.counts();
            assert_eq!(counts.input_non_finite, 1, "{name}, {what}: {counts:?}");
            assert_eq!(counts.output_non_finite, 0, "{name}, {what}: {counts:?}");
        }
    }
}

#[test]
fn a_whole_block_of_nan_costs_that_block_only() {
    for (name, settings) in settings() {
        let chain = spoiled_once(name, settings, |b| b.fill(f32::NAN), clean);
        assert_eq!(chain.counts().input_non_finite, BLOCK as u64, "{name}");
    }
}

#[test]
fn a_nan_in_the_reference_does_not_reach_the_canceller() {
    let settings = Settings {
        echo_cancellation: true,
        noise_suppression: false,
        ..Settings::default()
    };
    let chain = spoiled_once("reference", settings, clean, |b| {
        b[10] = f32::NAN;
        b[20] = f32::INFINITY;
    });
    let counts = chain.counts();
    assert_eq!(counts.reference_non_finite, 2, "{counts:?}");
    assert_eq!(counts.input_non_finite, 0, "{counts:?}");
}
