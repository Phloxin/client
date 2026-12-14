//! Test signal generation: speech sources, simulated echo paths, noises and the
//! scenes the suites run. All seeded and deterministic.

use crate::dsp::{self, Biquad, Rng, FS};
use std::path::{Path, PathBuf};

/// Active level of near-end speech at the microphone, dBFS.
pub const NEAR_LEVEL_DB: f64 = -26.0;
/// Active level of the far-end signal as rendered (the reference), dBFS.
pub const FAR_LEVEL_DB: f64 = -20.0;
/// Microphone self-noise, white, dBFS. Always present.
pub const SELF_NOISE_DB: f64 = -90.0;

pub struct Speech {
    pub far: Vec<f32>,
    pub near_tts: Vec<f32>,
    pub near_human: Vec<f32>,
    pub babble: Vec<Vec<f32>>,
}

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = hound::WavReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let spec = r.spec();
    assert_eq!(spec.sample_rate as usize, FS, "{} must be 48 kHz", path.display());
    assert_eq!(spec.channels, 1, "{} must be mono", path.display());
    match spec.sample_format {
        hound::SampleFormat::Int => {
            let s = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>().map(|v| v.unwrap() as f32 / s).collect()
        }
        hound::SampleFormat::Float => r.samples::<f32>().map(|v| v.unwrap()).collect(),
    }
}

pub fn write_wav(path: &Path, x: &[f32]) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: FS as u32,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for &v in x {
        w.write_sample(v).unwrap();
    }
    w.finalize().unwrap();
}

pub fn read_wav_f32(path: &Path) -> Vec<f32> {
    read_wav(path)
}

/// Loads the speech sources, high-passes them at 100 Hz (so the processors'
/// own high-pass filters do not show up as echo or noise reduction) and
/// normalises their active level.
pub fn load_speech(dir: &Path) -> Speech {
    let p = |n: &str| -> PathBuf { dir.join(n) };
    let prep = |mut x: Vec<f32>, lvl: f64| {
        dsp::highpass4(&mut x, 100.0);
        dsp::scale_to_active(&mut x, lvl);
        x
    };
    Speech {
        far: prep(read_wav(&p("far_moreau.wav")), FAR_LEVEL_DB),
        near_tts: prep(read_wav(&p("near_tts.wav")), NEAR_LEVEL_DB),
        near_human: prep(read_wav(&p("near_secretbroker.wav")), NEAR_LEVEL_DB),
        babble: ["babble_erock.wav", "babble_rancid.wav", "babble_yottie.wav", "babble_apostateabe.wav"]
            .iter()
            .map(|n| prep(read_wav(&p(n)), NEAR_LEVEL_DB))
            .collect(),
    }
}

pub fn secs(s: f64) -> usize {
    ((s * FS as f64) as usize) / dsp::BLOCK * dsp::BLOCK
}

/// Synthetic room impulse response: direct path, a few early reflections and an
/// exponentially decaying noise tail with the given RT60. The direct-to-tail
/// energy ratio falls as RT60 rises (+6 dB at 0.2 s, +3 dB at 0.4 s, 0 dB at 0.8 s).
pub fn rir(rt60: f64, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let len = (rt60 * 1.2 * FS as f64) as usize;
    let mut h = vec![0.0f32; len];
    h[0] = 1.0;
    for _ in 0..6 {
        let t = 1.0e-3 + rng.uniform() * 11.0e-3;
        let i = (t * FS as f64) as usize;
        let sign = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
        h[i] += (sign * (0.2 + 0.4 * rng.uniform()) * (-t * 60.0).exp()) as f32;
    }
    let start = (3.0e-3 * FS as f64) as usize;
    let mut tail = vec![0.0f32; len];
    for (i, v) in tail.iter_mut().enumerate().skip(start) {
        let t = i as f64 / FS as f64;
        *v = (rng.gauss() * (-6.907_755 * t / rt60).exp()) as f32;
    }
    Biquad::lowpass(6000.0, 0.707).run(&mut tail);
    let e_tail = tail.iter().map(|&v| (v as f64).powi(2)).sum::<f64>();
    let target = 0.5 * rt60 / 0.4;
    let g = (target / e_tail).sqrt() as f32;
    for (a, b) in h.iter_mut().zip(&tail) {
        *a += b * g;
    }
    h
}

#[derive(Clone, Debug)]
pub struct EchoPath {
    pub rt60: f64,
    pub delay_ms: f64,
    pub nonlinear: bool,
    pub drift_ppm: f64,
    /// (time in s, added delay in ms): the bulk delay jumps at that time.
    pub delay_change: Option<(f64, f64)>,
    pub seed: u64,
}

/// Loudspeaker soft clip, applied to the rendered signal before the speaker's
/// band limit. With the reference at -20 dBFS active, peaks near full scale are
/// compressed by about 5 dB and speech at -10 dBFS by about 1 dB.
pub fn soft_clip(x: &[f32]) -> Vec<f32> {
    const K: f32 = 2.0;
    x.iter().map(|&v| (K * v).tanh() / K).collect()
}

/// The echo as it reaches the microphone, before level scaling.
pub fn echo_of(far: &[f32], p: &EchoPath) -> Vec<f32> {
    let mut y: Vec<f32> = if p.nonlinear { soft_clip(far) } else { far.to_vec() };
    // Small laptop speaker: little below 250 Hz.
    Biquad::highpass(250.0, 0.707).run(&mut y);
    if p.drift_ppm != 0.0 {
        y = dsp::resample_ratio(&y, 1.0 + p.drift_ppm * 1e-6);
    }
    let h = rir(p.rt60, p.seed);
    let room = dsp::convolve(&y, &h);
    let d0 = (p.delay_ms * FS as f64 / 1000.0).round() as usize;
    match p.delay_change {
        None => dsp::delay(&room, d0),
        Some((at, extra_ms)) => {
            let d1 = d0 + (extra_ms * FS as f64 / 1000.0).round() as usize;
            let a = dsp::delay(&room, d0);
            let b = dsp::delay(&room, d1);
            let sw = secs(at);
            let fade = FS / 200; // 5 ms
            (0..room.len())
                .map(|i| {
                    if i < sw {
                        a[i]
                    } else if i >= sw + fade {
                        b[i]
                    } else {
                        let w = (i - sw) as f32 / fade as f32;
                        a[i] * (1.0 - w) + b[i] * w
                    }
                })
                .collect()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoiseKind {
    Fan,
    Keyboard,
    Babble,
}

impl NoiseKind {
    pub fn name(self) -> &'static str {
        match self {
            NoiseKind::Fan => "fan",
            NoiseKind::Keyboard => "keyboard",
            NoiseKind::Babble => "babble",
        }
    }
}

/// Stationary fan-like noise: pink noise low-passed at 3 kHz, motor hum at 120
/// and 240 Hz, and a slow +-1 dB swell.
pub fn fan_noise(len: usize, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let (mut b0, mut b1, mut b2, mut b3, mut b4, mut b5, mut b6) = (0.0f64, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut x: Vec<f32> = (0..len)
        .map(|_| {
            let w = rng.gauss();
            b0 = 0.99886 * b0 + w * 0.0555179;
            b1 = 0.99332 * b1 + w * 0.0750759;
            b2 = 0.96900 * b2 + w * 0.1538520;
            b3 = 0.86650 * b3 + w * 0.3104856;
            b4 = 0.55000 * b4 + w * 0.5329522;
            b5 = -0.7616 * b5 - w * 0.0168980;
            let pink = b0 + b1 + b2 + b3 + b4 + b5 + b6 + w * 0.5362;
            b6 = w * 0.115926;
            pink as f32
        })
        .collect();
    dsp::lowpass4(&mut x, 3000.0);
    dsp::highpass4(&mut x, 40.0);
    dsp::scale_to_rms(&mut x, -20.0);
    let hum = 10f64.powf(-32.0 / 20.0) * 2f64.sqrt();
    for (i, v) in x.iter_mut().enumerate() {
        let t = i as f64 / FS as f64;
        let swell = 10f64.powf((1.0 * (2.0 * std::f64::consts::PI * 0.3 * t).sin()) / 20.0);
        let h = hum * ((2.0 * std::f64::consts::PI * 120.0 * t).sin() + 0.5 * (2.0 * std::f64::consts::PI * 240.0 * t).sin());
        *v = ((*v as f64) * swell + h) as f32;
    }
    x
}

/// Keyboard-like clicks: bursts of typing (2-5 s) with pauses (0.5-2 s), keys
/// every 60-250 ms, each a 2-6 kHz noise click plus a low thump, +-6 dB.
pub fn keyboard_noise(len: usize, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let mut x = vec![0.0f32; len];
    let mut t = (rng.uniform() * 0.3 * FS as f64) as usize;
    let mut burst_end = t + ((2.0 + 3.0 * rng.uniform()) * FS as f64) as usize;
    while t < len {
        let amp = 10f64.powf((rng.uniform() * 12.0 - 6.0) / 20.0);
        let mut click: Vec<f32> = (0..FS / 40)
            .map(|i| {
                let tt = i as f64 / FS as f64;
                (rng.gauss() * (-tt / 0.003).exp()) as f32
            })
            .collect();
        Biquad::bandpass(3500.0, 0.8).run(&mut click);
        for (i, c) in click.iter().enumerate() {
            let tt = i as f64 / FS as f64;
            let thump = 0.6 * (2.0 * std::f64::consts::PI * 300.0 * tt).sin() * (-tt / 0.008).exp();
            if t + i < len {
                x[t + i] += ((*c as f64 * 3.0 + thump) * amp) as f32;
            }
        }
        t += ((0.06 + 0.19 * rng.uniform()) * FS as f64) as usize;
        if t > burst_end {
            t += ((0.5 + 1.5 * rng.uniform()) * FS as f64) as usize;
            burst_end = t + ((2.0 + 3.0 * rng.uniform()) * FS as f64) as usize;
        }
    }
    x
}

/// Babble: four other speakers summed, each from a seeded offset.
pub fn babble_noise(len: usize, speech: &Speech, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let mut x = vec![0.0f32; len];
    for src in &speech.babble {
        let off = (rng.uniform() * src.len() as f64) as usize;
        for (i, v) in x.iter_mut().enumerate() {
            *v += src[(off + i) % src.len()];
        }
    }
    x
}

pub fn self_noise(len: usize, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed ^ 0x5E1F);
    let g = 10f64.powf(SELF_NOISE_DB / 20.0);
    (0..len).map(|_| (rng.gauss() * g) as f32).collect()
}

/// Noise scaled to `snr_db` below the near-end active level (long-term RMS).
pub fn noise(kind: NoiseKind, len: usize, snr_db: f64, speech: &Speech, seed: u64) -> Vec<f32> {
    let mut n = match kind {
        NoiseKind::Fan => fan_noise(len, seed),
        NoiseKind::Keyboard => keyboard_noise(len, seed),
        NoiseKind::Babble => babble_noise(len, speech, seed),
    };
    dsp::scale_to_rms(&mut n, NEAR_LEVEL_DB - snr_db);
    n
}

/// One test input: what the processor gets, and the components it was built from.
pub struct Scene {
    pub name: String,
    /// Reference (loudspeaker signal as rendered).
    pub far: Vec<f32>,
    /// Microphone = near + echo + noise.
    pub mic: Vec<f32>,
    pub near: Vec<f32>,
    pub echo: Vec<f32>,
    pub noise: Vec<f32>,
    /// The bulk delay the client reports to the processor, ms.
    pub hint_ms: i32,
    pub far_single: (usize, usize),
    pub double_talk: (usize, usize),
    pub near_single: (usize, usize),
    pub delay_change_at: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct AecCase {
    pub path: EchoPath,
    /// Echo active level relative to the near-end active level, dB.
    pub echo_rel_db: f64,
    pub hint_err_ms: f64,
    pub noise: Option<(NoiseKind, f64)>,
}

impl AecCase {
    pub fn label(&self) -> String {
        let mut s = format!(
            "d{}_rt{}_e{}",
            self.path.delay_ms as i32,
            (self.path.rt60 * 10.0).round() as i32,
            self.echo_rel_db as i32
        );
        if self.path.nonlinear {
            s += "_clip";
        }
        if self.hint_err_ms != 0.0 {
            s += &format!("_hint{:+}", self.hint_err_ms as i32);
        }
        if self.path.drift_ppm != 0.0 {
            s += &format!("_drift{}", self.path.drift_ppm as i32);
        }
        if let Some((_, ms)) = self.path.delay_change {
            s += &format!("_jump{}", ms as i32);
        }
        if let Some((k, snr)) = self.noise {
            s += &format!("_{}{}", k.name(), snr as i32);
        }
        s
    }
}

/// 50 s: far single talk 0-25 s, double talk 25-40 s, near single talk 40-50 s.
pub fn aec_scene(sp: &Speech, c: &AecCase) -> Scene {
    let total = secs(50.0);
    let mut far = vec![0.0f32; total];
    let far_end = secs(40.0);
    far[..far_end].copy_from_slice(&sp.far[..far_end]);
    let mut near = vec![0.0f32; total];
    let ns = secs(25.0);
    near[ns..].copy_from_slice(&sp.near_tts[..total - ns]);
    let mut echo = echo_of(&far, &c.path);
    let g = 10f64.powf((NEAR_LEVEL_DB + c.echo_rel_db - dsp::active_level_db(&echo)) / 20.0) as f32;
    echo.iter_mut().for_each(|v| *v *= g);
    let mut noise = self_noise(total, c.path.seed);
    if let Some((k, snr)) = c.noise {
        dsp::add(&mut noise, &crate::signals::noise(k, total, snr, sp, c.path.seed + 77));
    }
    let mut mic = near.clone();
    dsp::add(&mut mic, &echo);
    dsp::add(&mut mic, &noise);
    Scene {
        name: c.label(),
        far,
        mic,
        near,
        echo,
        noise,
        hint_ms: (c.path.delay_ms + c.hint_err_ms).round() as i32,
        far_single: (0, ns),
        double_talk: (ns, far_end),
        near_single: (far_end, total),
        delay_change_at: c.path.delay_change.map(|(at, _)| secs(at)),
    }
}

/// Near-end speech with noise and no far end at all. `voice` 0 = TTS, 1 = human.
pub fn ns_scene(sp: &Speech, voice: usize, kind: Option<(NoiseKind, f64)>, secs_len: f64, seed: u64) -> Scene {
    let total = secs(secs_len);
    let src = if voice == 0 { &sp.near_tts } else { &sp.near_human };
    let near = src[..total].to_vec();
    let mut noise = self_noise(total, seed);
    let mut name = format!("{}", if voice == 0 { "tts" } else { "human" });
    if let Some((k, snr)) = kind {
        dsp::add(&mut noise, &self::noise(k, total, snr, sp, seed + 13));
        name += &format!("_{}{}", k.name(), snr as i32);
    } else {
        name += "_clean";
    }
    let mut mic = near.clone();
    dsp::add(&mut mic, &noise);
    Scene {
        name,
        far: vec![0.0; total],
        mic,
        near,
        echo: vec![0.0; total],
        noise,
        hint_ms: 60,
        far_single: (0, 0),
        double_talk: (0, 0),
        near_single: (0, total),
        delay_change_at: None,
    }
}

/// 30 s of talking in 5 s turns separated by 3 s pauses, at an active level of
/// `level_db` (or with peaks at `peak_db`), over fan noise 30 dB below it.
pub fn agc_scene(sp: &Speech, level_db: Option<f64>, peak_db: Option<f64>, seed: u64) -> Scene {
    let total = secs(30.0);
    let mut near = vec![0.0f32; total];
    let mut src_pos = 0;
    let mut t = 0;
    let turn = secs(5.0);
    let pause = secs(3.0);
    while t < total {
        let end = (t + turn).min(total);
        near[t..end].copy_from_slice(&sp.near_human[src_pos..src_pos + (end - t)]);
        src_pos += end - t;
        t = end + pause;
    }
    let lvl = if let Some(l) = level_db {
        dsp::scale_to_active(&mut near, l);
        l
    } else {
        let pk = near.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let g = 10f64.powf(peak_db.unwrap() / 20.0) as f32 / pk;
        near.iter_mut().for_each(|v| *v *= g);
        dsp::active_level_db(&near)
    };
    let mut noise = fan_noise(total, seed);
    dsp::scale_to_rms(&mut noise, lvl - 30.0);
    dsp::add(&mut noise, &self_noise(total, seed));
    let mut mic = near.clone();
    dsp::add(&mut mic, &noise);
    // A capture device clips at full scale.
    let clipped = mic.iter().filter(|v| v.abs() > 1.0).count();
    mic.iter_mut().for_each(|v| *v = v.clamp(-1.0, 1.0));
    let name = match (level_db, peak_db) {
        (Some(l), _) if clipped > 0 => format!("active{}_clipped{}", l as i32, clipped),
        (Some(l), _) => format!("active{}", l as i32),
        (_, Some(p)) => format!("peak{}", p as i32),
        _ => unreachable!(),
    };
    Scene {
        name,
        far: vec![0.0; total],
        mic,
        near,
        echo: vec![0.0; total],
        noise,
        hint_ms: 60,
        far_single: (0, 0),
        double_talk: (0, 0),
        near_single: (0, total),
        delay_change_at: None,
    }
}
