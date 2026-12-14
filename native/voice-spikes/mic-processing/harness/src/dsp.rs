//! Signal helpers: a seeded RNG, biquads, FFT convolution, fractional resampling
//! and level measurement. Everything here is deterministic.

use rustfft::{num_complex::Complex32, FftPlanner};
use std::f64::consts::PI;

pub const FS: usize = 48_000;
pub const BLOCK: usize = FS / 100;

/// SplitMix64: small, seeded, identical on every platform.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Standard normal (Box-Muller).
    pub fn gauss(&mut self) -> f64 {
        let u1 = self.uniform().max(1e-300);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
    }
}

/// RBJ biquad, direct form I in f64.
#[derive(Clone, Copy)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    fn from_coeffs(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Biquad { b: [b0 / a0, b1 / a0, b2 / a0], a: [a1 / a0, a2 / a0], x: [0.0; 2], y: [0.0; 2] }
    }
    pub fn highpass(f0: f64, q: f64) -> Self {
        let w = 2.0 * PI * f0 / FS as f64;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        Self::from_coeffs((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }
    pub fn lowpass(f0: f64, q: f64) -> Self {
        let w = 2.0 * PI * f0 / FS as f64;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        Self::from_coeffs((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }
    pub fn bandpass(f0: f64, q: f64) -> Self {
        let w = 2.0 * PI * f0 / FS as f64;
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * q);
        Self::from_coeffs(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }
    pub fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
    pub fn run(mut self, sig: &mut [f32]) {
        for s in sig.iter_mut() {
            *s = self.process(*s as f64) as f32;
        }
    }
}

/// 4th-order Butterworth high-pass (two cascaded sections).
pub fn highpass4(sig: &mut [f32], f0: f64) {
    Biquad::highpass(f0, 0.541_196_1).run(sig);
    Biquad::highpass(f0, 1.306_563_0).run(sig);
}

pub fn lowpass4(sig: &mut [f32], f0: f64) {
    Biquad::lowpass(f0, 0.541_196_1).run(sig);
    Biquad::lowpass(f0, 1.306_563_0).run(sig);
}

/// Linear convolution through FFT overlap-add. Output length = x.len() (the tail
/// past the input is dropped, like a live stream).
pub fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let n_fft = (h.len() * 2).next_power_of_two().max(4096);
    let step = n_fft - h.len() + 1;
    let mut planner = FftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(n_fft);
    let inv = planner.plan_fft_inverse(n_fft);
    let mut hf: Vec<Complex32> = h.iter().map(|&v| Complex32::new(v, 0.0)).collect();
    hf.resize(n_fft, Complex32::new(0.0, 0.0));
    fwd.process(&mut hf);
    let mut out = vec![0.0f32; x.len() + n_fft];
    let mut buf = vec![Complex32::new(0.0, 0.0); n_fft];
    let scale = 1.0 / n_fft as f32;
    let mut pos = 0;
    while pos < x.len() {
        let end = (pos + step).min(x.len());
        for (i, b) in buf.iter_mut().enumerate() {
            *b = if pos + i < end { Complex32::new(x[pos + i], 0.0) } else { Complex32::new(0.0, 0.0) };
        }
        fwd.process(&mut buf);
        for (b, hv) in buf.iter_mut().zip(hf.iter()) {
            *b *= hv;
        }
        inv.process(&mut buf);
        for (i, b) in buf.iter().enumerate() {
            out[pos + i] += b.re * scale;
        }
        pos += step;
    }
    out.truncate(x.len());
    out
}

/// Delays a signal by `d` samples (zeros in front), keeping its length.
pub fn delay(x: &[f32], d: usize) -> Vec<f32> {
    let mut out = vec![0.0; x.len()];
    if d < x.len() {
        out[d..].copy_from_slice(&x[..x.len() - d]);
    }
    out
}

/// Reads `x` at positions t * ratio (ratio > 1 plays faster), windowed-sinc
/// interpolation with 32 taps per side. Used for clock drift.
pub fn resample_ratio(x: &[f32], ratio: f64) -> Vec<f32> {
    const HALF: isize = 32;
    let n = x.len();
    let mut out = vec![0.0f32; n];
    for (i, o) in out.iter_mut().enumerate() {
        let t = i as f64 * ratio;
        let ti = t.floor() as isize;
        let frac = t - ti as f64;
        let mut acc = 0.0f64;
        for k in -HALF + 1..=HALF {
            let idx = ti + k;
            if idx < 0 || idx as usize >= n {
                continue;
            }
            let d = k as f64 - frac;
            let sinc = if d.abs() < 1e-12 { 1.0 } else { (PI * d).sin() / (PI * d) };
            let w = 0.5 + 0.5 * (PI * d / HALF as f64).cos();
            acc += x[idx as usize] as f64 * sinc * w;
        }
        *o = acc as f32;
    }
    out
}

pub fn power(x: &[f32]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64
}

pub fn db(p: f64) -> f64 {
    10.0 * p.max(1e-20).log10()
}

pub fn rms_db(x: &[f32]) -> f64 {
    db(power(x))
}

/// Per-frame power (frame length `len`).
pub fn frame_powers(x: &[f32], len: usize) -> Vec<f64> {
    x.chunks(len).map(power).collect()
}

/// Active speech level, a simplified ITU-T P.56: power of the 20 ms frames
/// within 30 dB of the loudest 5 % of frames.
pub fn active_level_db(x: &[f32]) -> f64 {
    let fp = frame_powers(x, FS / 50);
    let mut dbs: Vec<f64> = fp.iter().map(|&p| db(p)).collect();
    dbs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if dbs.is_empty() {
        return -200.0;
    }
    let top = dbs[(dbs.len() as f64 * 0.95) as usize].max(-150.0);
    let thr = top - 30.0;
    let act: Vec<f64> = fp.iter().copied().filter(|&p| db(p) > thr).collect();
    db(act.iter().sum::<f64>() / act.len().max(1) as f64)
}

/// Per-sample voice activity mask on 20 ms frames, from a clean signal.
pub fn activity_mask_frames(x: &[f32], frame: usize, below_active_db: f64) -> Vec<bool> {
    let lvl = active_level_db(x);
    frame_powers(x, frame).iter().map(|&p| db(p) > lvl - below_active_db).collect()
}

pub fn scale_to_active(x: &mut [f32], target_db: f64) {
    let g = 10f64.powf((target_db - active_level_db(x)) / 20.0) as f32;
    x.iter_mut().for_each(|v| *v *= g);
}

pub fn scale_to_rms(x: &mut [f32], target_db: f64) {
    let g = 10f64.powf((target_db - rms_db(x)) / 20.0) as f32;
    x.iter_mut().for_each(|v| *v *= g);
}

pub fn add(a: &mut [f32], b: &[f32]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x += *y;
    }
}

/// Real STFT magnitudes squared, Hann window, `n` point, hop `hop`.
pub fn stft_power(x: &[f32], n: usize, hop: usize) -> Vec<Vec<f32>> {
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(n);
    let win: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()) as f32).collect();
    let mut frames = Vec::new();
    let mut buf = vec![Complex32::new(0.0, 0.0); n];
    let mut pos = 0;
    while pos + n <= x.len() {
        for i in 0..n {
            buf[i] = Complex32::new(x[pos + i] * win[i], 0.0);
        }
        fft.process(&mut buf);
        frames.push(buf[..n / 2 + 1].iter().map(|c| c.norm_sqr()).collect());
        pos += hop;
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resample_ratio_keeps_a_tone_clean() {
        let n = 5 * FS;
        let f = 1000.0;
        let x: Vec<f32> = (0..n).map(|i| (2.0 * PI * f * i as f64 / FS as f64).sin() as f32).collect();
        let r = 1.0 + 100e-6;
        let y = resample_ratio(&x, r);
        let err: Vec<f32> = (100..n - 100)
            .map(|i| y[i] - (2.0 * PI * f * i as f64 * r / FS as f64).sin() as f32)
            .collect();
        let e = rms_db(&err);
        assert!(e < -50.0, "error {e} dB");
    }
}
