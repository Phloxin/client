//! The candidates behind one trait. Every call carries one 10 ms block of 48 kHz
//! mono f32 in [-1, 1]. Per block the harness calls `render` with what the
//! loudspeaker played, then `capture` with what the microphone picked up.

use crate::dsp::{BLOCK, FS};

pub trait Processor {
    fn render(&mut self, far: &[f32]);
    fn capture(&mut self, mic: &[f32], out: &mut [f32]);
}

/// A named configuration. `make(hint_ms)` builds a fresh instance; `hint_ms` is
/// the bulk render-to-capture delay the client would report.
pub struct Spec {
    pub name: &'static str,
    pub family: &'static str,
    pub does: &'static str,
    pub make: fn(i32) -> Box<dyn Processor>,
}

pub struct Passthrough;
impl Processor for Passthrough {
    fn render(&mut self, _far: &[f32]) {}
    fn capture(&mut self, mic: &[f32], out: &mut [f32]) {
        out.copy_from_slice(mic);
    }
}

// ---------------------------------------------------------------- sonora
#[cfg(feature = "sonora")]
pub mod sonora_c {
    use super::*;
    use sonora::config as sc;

    pub struct Sonora {
        apm: sonora::AudioProcessing,
        scratch: Vec<f32>,
        hint: Option<i32>,
    }

    impl Processor for Sonora {
        fn render(&mut self, far: &[f32]) {
            self.apm.process_render_f32(&[far], &mut [&mut self.scratch[..]]).unwrap();
        }
        fn capture(&mut self, mic: &[f32], out: &mut [f32]) {
            if let Some(h) = self.hint {
                let _ = self.apm.set_stream_delay_ms(h);
            }
            self.apm.process_capture_f32(&[mic], &mut [out]).unwrap();
        }
    }

    #[derive(Clone, Copy)]
    pub struct Parts {
        pub aec: bool,
        pub hint: bool,
        pub ns: Option<sc::NoiseSuppressionLevel>,
        pub agc2: bool,
        pub hpf: bool,
        pub rate32: bool,
    }

    pub fn make(p: Parts, hint_ms: i32) -> Box<dyn Processor> {
        let cfg = sonora::Config {
            echo_canceller: p.aec.then(sc::EchoCanceller::default),
            noise_suppression: p.ns.map(|level| sc::NoiseSuppression { level, ..Default::default() }),
            high_pass_filter: p.hpf.then(sc::HighPassFilter::default),
            // sonora defaults to 32 kHz internal processing (drops 16-24 kHz); the
            // C++ library and Chromium default to 48 kHz.
            pipeline: sc::Pipeline { maximum_internal_processing_rate: if p.rate32 { sc::MaxProcessingRate::Rate32kHz } else { sc::MaxProcessingRate::Rate48kHz }, ..Default::default() },
            gain_controller2: p.agc2.then(|| sc::GainController2 {
                input_volume_controller: false,
                adaptive_digital: Some(sc::AdaptiveDigital::default()),
                fixed_digital: sc::FixedDigital::default(),
            }),
            ..Default::default()
        };
        let apm = sonora::AudioProcessing::builder()
            .config(cfg)
            .capture_config(sonora::StreamConfig::new(FS as u32, 1))
            .render_config(sonora::StreamConfig::new(FS as u32, 1))
            .build();
        Box::new(Sonora { apm, scratch: vec![0.0; BLOCK], hint: p.hint.then_some(hint_ms) })
    }
}

// ---------------------------------------------------------------- aec3 (RubyBit)
#[cfg(feature = "aec3")]
pub mod aec3_c {
    use super::*;
    use aec3::nodes::audio::AudioFormat;
    use aec3::pipelines::linear;

    pub struct Aec3 {
        p: linear::LinearPipeline,
    }

    impl Processor for Aec3 {
        fn render(&mut self, far: &[f32]) {
            self.p.handle_render_frame(far).unwrap();
        }
        fn capture(&mut self, mic: &[f32], out: &mut [f32]) {
            if !self.p.process_capture_frame(mic, out).unwrap() {
                out.fill(0.0);
            }
        }
    }

    pub fn make(ns: bool, agc: bool, hint_ms: i32) -> Box<dyn Processor> {
        let f = AudioFormat::ten_ms(FS as u32, 1);
        let p = linear::builder(f, f)
            .initial_delay_ms(hint_ms)
            .enable_high_pass_filter(true)
            .enable_noise_suppression(ns)
            .enable_gain_controller2(agc)
            .enable_post_filter(false)
            .build()
            .unwrap();
        Box::new(Aec3 { p })
    }
}

// ---------------------------------------------------------------- nnnoiseless
#[cfg(feature = "nnnoiseless")]
pub mod rnn {
    use super::*;
    pub struct Nn {
        st: Box<nnnoiseless::DenoiseState<'static>>,
        inb: Vec<f32>,
        outb: Vec<f32>,
    }
    impl Processor for Nn {
        fn render(&mut self, _far: &[f32]) {}
        fn capture(&mut self, mic: &[f32], out: &mut [f32]) {
            for (d, &s) in self.inb.iter_mut().zip(mic) {
                *d = s * 32768.0;
            }
            self.st.process_frame(&mut self.outb, &self.inb);
            for (o, &s) in out.iter_mut().zip(&self.outb) {
                *o = s / 32768.0;
            }
        }
    }
    pub fn make() -> Box<dyn Processor> {
        assert_eq!(nnnoiseless::DenoiseState::FRAME_SIZE, BLOCK);
        Box::new(Nn { st: nnnoiseless::DenoiseState::new(), inb: vec![0.0; BLOCK], outb: vec![0.0; BLOCK] })
    }
}

// ---------------------------------------------------------------- the chain that ships
#[cfg(feature = "pylon")]
pub mod pylon {
    use super::*;
    use pylon_voice_capture::{MicChain, Settings};
    use std::time::{Duration, Instant};

    /// The chain driven as the client drives it: each far block handed in with the time it
    /// reaches the loudspeaker, each microphone block with its capture time. The harness's blocks
    /// are captured every 10 ms; the far block of the same index is stamped to play `hint_ms`
    /// later (the bulk delay the clocks state, wrong by the case's error).
    pub struct Chain {
        chain: MicChain,
        base: Instant,
        hint: f64,
        block: u64,
        far: [f32; BLOCK],
        mic: [f32; BLOCK],
    }

    impl Chain {
        fn capture_time(&self) -> Instant {
            self.base + Duration::from_millis(10 * self.block)
        }
    }

    impl Processor for Chain {
        fn render(&mut self, far: &[f32]) {
            self.far.copy_from_slice(far);
            let capture = self.capture_time();
            let play = if self.hint >= 0.0 {
                capture + Duration::from_secs_f64(self.hint / 1000.0)
            } else {
                capture - Duration::from_secs_f64(-self.hint / 1000.0)
            };
            self.chain.push_reference(&self.far, play);
        }
        fn capture(&mut self, mic: &[f32], out: &mut [f32]) {
            self.mic.copy_from_slice(mic);
            let capture = self.capture_time();
            self.chain.process(&mut self.mic, capture);
            out.copy_from_slice(&self.mic);
            self.block += 1;
        }
    }

    pub fn make(echo: bool, noise: bool, agc: bool, hint_ms: i32) -> Box<dyn Processor> {
        let settings = Settings { echo_cancellation: echo, noise_suppression: noise, gain_control: agc, gate: false, ..Settings::default() };
        Box::new(Chain {
            chain: MicChain::new(settings),
            // Far enough ahead that a negative stated delay stays after it.
            base: Instant::now() + Duration::from_secs(1),
            hint: f64::from(hint_ms),
            block: 0,
            far: [0.0; BLOCK],
            mic: [0.0; BLOCK],
        })
    }
}

/// Every configuration the suites can run.
pub fn all() -> Vec<Spec> {
    let mut v: Vec<Spec> = vec![Spec {
        name: "passthrough",
        family: "none",
        does: "identity",
        make: |_| Box::new(Passthrough),
    }];
    #[cfg(feature = "sonora")]
    {
        use sonora::config::NoiseSuppressionLevel as L;
        use sonora_c::Parts;
        const N: Parts = Parts { aec: false, hint: true, ns: None, agc2: false, hpf: false, rate32: false };
        v.extend([
            Spec { name: "sonora.none", family: "sonora", does: "nothing enabled", make: |h| sonora_c::make(N, h) },
            Spec { name: "sonora.aec-32k", family: "sonora", does: "AEC3 at sonora's default 32 kHz internal rate", make: |h| sonora_c::make(Parts { aec: true, rate32: true, ..N }, h) },
            Spec { name: "sonora.hpf", family: "sonora", does: "HPF only", make: |h| sonora_c::make(Parts { hpf: true, ..N }, h) },
            Spec { name: "sonora.aec", family: "sonora", does: "AEC3 (+its HPF), delay reported", make: |h| sonora_c::make(Parts { aec: true, ..N }, h) },
            Spec { name: "sonora.aec-nohint", family: "sonora", does: "AEC3, no delay reported", make: |h| sonora_c::make(Parts { aec: true, hint: false, ..N }, h) },
            Spec { name: "sonora.ns-high", family: "sonora", does: "NS High (+HPF)", make: |h| sonora_c::make(Parts { ns: Some(L::High), hpf: true, ..N }, h) },
            Spec { name: "sonora.ns-veryhigh", family: "sonora", does: "NS VeryHigh (+HPF)", make: |h| sonora_c::make(Parts { ns: Some(L::VeryHigh), hpf: true, ..N }, h) },
            Spec { name: "sonora.agc2", family: "sonora", does: "AGC2 adaptive digital (+HPF)", make: |h| sonora_c::make(Parts { agc2: true, hpf: true, ..N }, h) },
            Spec { name: "sonora.full", family: "sonora", does: "HPF+AEC3+NS High+AGC2", make: |h| sonora_c::make(Parts { aec: true, ns: Some(L::High), agc2: true, hpf: true, ..N }, h) },
        ]);
    }
    #[cfg(feature = "aec3")]
    v.extend([
        Spec { name: "aec3rs.aec", family: "aec3rs", does: "AEC3 (+HPF), initial delay = reported", make: |h| aec3_c::make(false, false, h) },
        Spec { name: "aec3rs.aec+ns", family: "aec3rs", does: "HPF+AEC3+NS (crate default NS config)", make: |h| aec3_c::make(true, false, h) },
        Spec { name: "aec3rs.full", family: "aec3rs", does: "HPF+AEC3+NS+AGC2 (crate defaults, no post filter)", make: |h| aec3_c::make(true, true, h) },
    ]);
    #[cfg(feature = "nnnoiseless")]
    v.push(Spec { name: "nnnoiseless", family: "nnnoiseless", does: "RNNoise (original 2017 model), pure Rust", make: |_| rnn::make() });
    #[cfg(feature = "pylon")]
    v.extend([
        Spec { name: "pylon.aec", family: "pylon", does: "the chain: HPF + AEC3 (sonora, 48 kHz), reference by its time stamps", make: |h| pylon::make(true, false, false, h) },
        Spec { name: "pylon.ns", family: "pylon", does: "the chain: RNNoise (nnnoiseless) only, the Electron default", make: |h| pylon::make(false, true, false, h) },
        Spec { name: "pylon.agc", family: "pylon", does: "the chain: AGC2 adaptive digital (sonora) only", make: |h| pylon::make(false, false, true, h) },
        Spec { name: "pylon.aec+ns", family: "pylon", does: "the chain: AEC3 then RNNoise (the default with echo cancellation on)", make: |h| pylon::make(true, true, false, h) },
        Spec { name: "pylon.full", family: "pylon", does: "the chain: AEC3, RNNoise, AGC2", make: |h| pylon::make(true, true, true, h) },
    ]);
    v
}
