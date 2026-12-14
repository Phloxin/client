// Generated test signals and the measurements on them: speech-like voices, rooms, noise, and two
// devices whose clocks may drift. Everything seeded and deterministic; no files.
#![allow(dead_code)]

use std::time::{Duration, Instant};

use pylon_voice_capture::{BLOCK, BlockFacts, MicChain, Settings};

pub const FS: f64 = 48_000.0;

/// SplitMix64.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn gauss(&mut self) -> f64 {
        let u1 = self.uniform().max(1e-300);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// A biquad from the Audio EQ Cookbook (Q linear).
#[derive(Clone, Copy)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    s: [f64; 2],
}

impl Biquad {
    fn make(kind: u8, f0: f64, q: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * f0 / FS;
        let (sn, cs) = w0.sin_cos();
        let alpha = sn / (2.0 * q);
        let a0 = 1.0 + alpha;
        let b = match kind {
            0 => [(1.0 - cs) / 2.0, 1.0 - cs, (1.0 - cs) / 2.0],
            1 => [(1.0 + cs) / 2.0, -(1.0 + cs), (1.0 + cs) / 2.0],
            _ => [alpha, 0.0, -alpha],
        };
        Biquad {
            b: [b[0] / a0, b[1] / a0, b[2] / a0],
            a: [-2.0 * cs / a0, (1.0 - alpha) / a0],
            s: [0.0; 2],
        }
    }
    pub fn lowpass(f0: f64, q: f64) -> Self {
        Self::make(0, f0, q)
    }
    pub fn highpass(f0: f64, q: f64) -> Self {
        Self::make(1, f0, q)
    }
    pub fn bandpass(f0: f64, q: f64) -> Self {
        Self::make(2, f0, q)
    }
    pub fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.s[0];
        self.s[0] = self.b[1] * x - self.a[0] * y + self.s[1];
        self.s[1] = self.b[2] * x - self.a[1] * y;
        y
    }
    pub fn run(mut self, x: &mut [f32]) {
        for v in x.iter_mut() {
            *v = self.process(f64::from(*v)) as f32;
        }
    }
}

pub fn power(x: &[f32]) -> f64 {
    x.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() / x.len().max(1) as f64
}

pub fn db(p: f64) -> f64 {
    10.0 * p.max(1e-20).log10()
}

/// Active level (dBFS): the mean power of the 50 ms frames within 30 dB of the loudest.
pub fn active_level_db(x: &[f32]) -> f64 {
    let frame = 2400;
    let p: Vec<f64> = x.chunks(frame).map(power).collect();
    let max = p.iter().cloned().fold(0.0, f64::max);
    let on: Vec<f64> = p.iter().cloned().filter(|&v| v > max * 1e-3).collect();
    db(on.iter().sum::<f64>() / on.len().max(1) as f64)
}

pub fn scale_to_active(x: &mut [f32], target_db: f64) {
    let g = 10f64.powf((target_db - active_level_db(x)) / 20.0) as f32;
    x.iter_mut().for_each(|v| *v *= g);
}

pub fn add(a: &mut [f32], b: &[f32]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x += y;
    }
}

/// A voice: a glottal pulse train on a wandering pitch through three formant resonators that move
/// per syllable, syllables of 120 to 300 ms, words of two to four syllables, pauses between words
/// and longer ones between phrases, and a little breath noise for consonants. `f0` sets the voice.
pub fn voice(seconds: f64, f0: f64, seed: u64) -> Vec<f32> {
    let n = (seconds * FS) as usize;
    let mut rng = Rng::new(seed);
    let mut env = vec![0.0f32; n];
    let mut formants = vec![[500.0f64, 1500.0, 2500.0]; n];
    let vowels = [
        [730.0, 1090.0, 2440.0],
        [270.0, 2290.0, 3010.0],
        [300.0, 870.0, 2240.0],
        [530.0, 1840.0, 2480.0],
        [570.0, 840.0, 2410.0],
        [440.0, 1020.0, 2240.0],
    ];
    let mut t = (0.1 * FS) as usize;
    while t < n {
        let syllables = 2 + (rng.uniform() * 3.0) as usize;
        for _ in 0..syllables {
            let len = ((0.12 + 0.18 * rng.uniform()) * FS) as usize;
            let v = vowels[(rng.uniform() * vowels.len() as f64) as usize % vowels.len()];
            let peak = 0.5 + 0.5 * rng.uniform();
            for i in 0..len {
                if t + i >= n {
                    break;
                }
                let ph = i as f64 / len as f64;
                env[t + i] = (peak * (std::f64::consts::PI * ph).sin().powf(0.7)) as f32;
                formants[t + i] = v;
            }
            t += len;
        }
        t += ((0.08 + 0.35 * rng.uniform()) * FS) as usize;
        if rng.uniform() < 0.25 {
            t += ((0.4 + 0.6 * rng.uniform()) * FS) as usize;
        }
    }
    let mut out = vec![0.0f32; n];
    let mut phase = 0.0f64;
    let mut glide = 0.0f64;
    let mut res = [
        Biquad::bandpass(500.0, 8.0),
        Biquad::bandpass(1500.0, 10.0),
        Biquad::bandpass(2500.0, 12.0),
    ];
    let mut last = [0.0f64; 3];
    let mut breath = Biquad::highpass(2500.0, 0.7);
    for i in 0..n {
        glide += (rng.gauss() * 0.0004 - glide * 0.0002).clamp(-0.02, 0.02);
        let pitch = f0
            * (1.0 + 0.12 * (2.0 * std::f64::consts::PI * 0.7 * i as f64 / FS).sin() + glide)
                .max(0.5);
        phase += pitch / FS;
        let pulse = if phase >= 1.0 {
            phase -= 1.0;
            1.0
        } else {
            0.0
        };
        let f = formants[i];
        if f != last {
            res = [
                Biquad::bandpass(f[0], 8.0),
                Biquad::bandpass(f[1], 10.0),
                Biquad::bandpass(f[2], 12.0),
            ];
            last = f;
        }
        let src = pulse - 0.002;
        let y = res[0].process(src) + 0.6 * res[1].process(src) + 0.3 * res[2].process(src);
        let b = breath.process(rng.gauss()) * 0.02;
        out[i] = (y + b) as f32 * env[i];
    }
    Biquad::highpass(100.0, 0.7).run(&mut out);
    scale_to_active(&mut out, -26.0);
    out
}

/// A room: direct path, six early reflections and an exponentially decaying noise tail.
pub fn rir(rt60: f64, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let len = (rt60 * 1.2 * FS) as usize;
    let mut h = vec![0.0f32; len];
    h[0] = 1.0;
    for _ in 0..6 {
        let t = 1.0e-3 + rng.uniform() * 11.0e-3;
        let i = (t * FS) as usize;
        let sign = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
        h[i] += (sign * (0.2 + 0.4 * rng.uniform()) * (-t * 60.0).exp()) as f32;
    }
    let start = (3.0e-3 * FS) as usize;
    let mut tail = vec![0.0f32; len];
    for (i, v) in tail.iter_mut().enumerate().skip(start) {
        let t = i as f64 / FS;
        *v = (rng.gauss() * (-6.907_755 * t / rt60).exp()) as f32;
    }
    Biquad::lowpass(6000.0, 0.707).run(&mut tail);
    let e: f64 = tail.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    let g = ((0.5 * rt60 / 0.4) / e).sqrt() as f32;
    for (a, b) in h.iter_mut().zip(&tail) {
        *a += b * g;
    }
    h
}

/// In-place radix-2 FFT of `re`/`im` (length a power of two); `inverse` without the 1/n.
fn fft(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = 2.0 * std::f64::consts::PI / len as f64 * if inverse { 1.0 } else { -1.0 };
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (xr, xi) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
                let t = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = t;
            }
        }
        len <<= 1;
    }
}

/// Linear convolution, as long as `x`, by overlap-add.
pub fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let n = (2 * h.len()).next_power_of_two();
    let step = n - h.len() + 1;
    let (mut hr, mut hi) = (vec![0.0f64; n], vec![0.0f64; n]);
    for (d, &v) in hr.iter_mut().zip(h) {
        *d = f64::from(v);
    }
    fft(&mut hr, &mut hi, false);
    let mut y = vec![0.0f32; x.len()];
    let mut start = 0;
    while start < x.len() {
        let (mut xr, mut xi) = (vec![0.0f64; n], vec![0.0f64; n]);
        for (d, &v) in xr.iter_mut().zip(&x[start..(start + step).min(x.len())]) {
            *d = f64::from(v);
        }
        fft(&mut xr, &mut xi, false);
        for k in 0..n {
            let (a, b) = (xr[k] * hr[k] - xi[k] * hi[k], xr[k] * hi[k] + xi[k] * hr[k]);
            xr[k] = a;
            xi[k] = b;
        }
        fft(&mut xr, &mut xi, true);
        for (k, v) in xr.iter().enumerate() {
            if start + k < y.len() {
                y[start + k] += (v / n as f64) as f32;
            }
        }
        start += step;
    }
    y
}

pub fn delay(x: &[f32], d: usize) -> Vec<f32> {
    let mut y = vec![0.0f32; x.len()];
    if d < x.len() {
        y[d..].copy_from_slice(&x[..x.len() - d]);
    }
    y
}

/// `x` played on a clock `ppm` faster than the microphone's: sample i of the result is at
/// `i × (1 + ppm·1e-6)` in `x`, linearly interpolated.
pub fn resample(x: &[f32], ppm: f64) -> Vec<f32> {
    let r = 1.0 + ppm * 1e-6;
    (0..x.len())
        .map(|i| {
            let p = i as f64 * r;
            let j = p.floor() as usize;
            if j + 1 >= x.len() {
                return 0.0;
            }
            let f = (p - j as f64) as f32;
            x[j] * (1.0 - f) + x[j + 1] * f
        })
        .collect()
}

/// Pink noise low-passed at 3 kHz with a 120 Hz hum: a fan.
pub fn fan(seconds: f64, rms_db: f64, seed: u64) -> Vec<f32> {
    let n = (seconds * FS) as usize;
    let mut rng = Rng::new(seed);
    let mut b = [0.0f64; 7];
    let mut x: Vec<f32> = (0..n)
        .map(|_| {
            let w = rng.gauss();
            b[0] = 0.99886 * b[0] + w * 0.0555179;
            b[1] = 0.99332 * b[1] + w * 0.0750759;
            b[2] = 0.96900 * b[2] + w * 0.1538520;
            b[3] = 0.86650 * b[3] + w * 0.3104856;
            b[4] = 0.55000 * b[4] + w * 0.5329522;
            b[5] = -0.7616 * b[5] - w * 0.0168980;
            let pink = b[0] + b[1] + b[2] + b[3] + b[4] + b[5] + b[6] + w * 0.5362;
            b[6] = w * 0.115926;
            pink as f32
        })
        .collect();
    Biquad::lowpass(3000.0, 0.7).run(&mut x);
    Biquad::highpass(40.0, 0.7).run(&mut x);
    for (i, v) in x.iter_mut().enumerate() {
        *v += (0.2 * (2.0 * std::f64::consts::PI * 120.0 * i as f64 / FS).sin()) as f32;
    }
    let g = 10f64.powf((rms_db - db(power(&x))) / 20.0) as f32;
    x.iter_mut().for_each(|v| *v *= g);
    x
}

pub fn white(seconds: f64, rms_db: f64, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed);
    let g = 10f64.powf(rms_db / 20.0);
    (0..(seconds * FS) as usize)
        .map(|_| (rng.gauss() * g) as f32)
        .collect()
}

/// An echo scene: what the loudspeaker played (`far`), and at the microphone the near talker, the
/// echo and the noise, kept apart for measuring.
pub struct Scene {
    pub far: Vec<f32>,
    pub near: Vec<f32>,
    pub echo: Vec<f32>,
    pub noise: Vec<f32>,
    pub mic: Vec<f32>,
}

pub struct EchoPath {
    pub delay_ms: f64,
    pub rt60: f64,
    /// Echo active level against the near talker's, dB.
    pub echo_rel_db: f64,
    pub clip: bool,
    /// (at s, extra ms): the delay jumps.
    pub jump: Option<(f64, f64)>,
    /// The loudspeaker's clock against the microphone's.
    pub drift_ppm: f64,
}

impl Default for EchoPath {
    fn default() -> Self {
        EchoPath {
            delay_ms: 60.0,
            rt60: 0.3,
            echo_rel_db: -10.0,
            clip: false,
            jump: None,
            drift_ppm: 0.0,
        }
    }
}

/// `far_s` of far-end single talk, then `dt_s` of double talk, then `near_s` of the near talker
/// alone.
pub fn scene(path: &EchoPath, far_s: f64, dt_s: f64, near_s: f64) -> Scene {
    let total_s = far_s + dt_s + near_s;
    let n = (total_s * FS) as usize;
    let mut far = voice(far_s + dt_s, 110.0, 11);
    far.resize(n, 0.0);
    let mut near = vec![0.0f32; n];
    let near_voice = voice(dt_s + near_s, 190.0, 23);
    let at = (far_s * FS) as usize;
    near[at..at + near_voice.len().min(n - at)]
        .copy_from_slice(&near_voice[..near_voice.len().min(n - at)]);
    // Far end at −20 dBFS as rendered.
    let g = 10f64.powf(6.0 / 20.0) as f32;
    far.iter_mut().for_each(|v| *v *= g);
    let mut spk: Vec<f32> = if path.clip {
        far.iter().map(|&v| (2.0 * v).tanh() / 2.0).collect()
    } else {
        far.clone()
    };
    Biquad::highpass(250.0, 0.707).run(&mut spk);
    if path.drift_ppm != 0.0 {
        spk = resample(&spk, path.drift_ppm);
    }
    let room = convolve(&spk, &rir(path.rt60, 1000 + (path.rt60 * 10.0) as u64));
    let d0 = (path.delay_ms * FS / 1000.0).round() as usize;
    let mut echo = match path.jump {
        None => delay(&room, d0),
        Some((at_s, extra_ms)) => {
            let a = delay(&room, d0);
            let b = delay(&room, d0 + (extra_ms * FS / 1000.0).round() as usize);
            let sw = (at_s * FS) as usize;
            (0..n).map(|i| if i < sw { a[i] } else { b[i] }).collect()
        }
    };
    let ge = 10f64.powf((-26.0 + path.echo_rel_db - active_level_db(&echo)) / 20.0) as f32;
    echo.iter_mut().for_each(|v| *v *= ge);
    let noise = white(total_s, -90.0, 5);
    let mut mic = near.clone();
    add(&mut mic, &echo);
    add(&mut mic, &noise);
    Scene {
        far,
        near,
        echo,
        noise,
        mic,
    }
}

/// Runs `mic` through a chain, block by block, with the reference `far` handed in first with
/// play times `far_lead_ms` ahead of the microphone block's capture time (the bulk delay the
/// clocks state). Returns the output and every block's facts.
pub fn run(
    chain: &mut MicChain,
    far: &[f32],
    mic: &[f32],
    far_lead_ms: f64,
) -> (Vec<f32>, Vec<BlockFacts>) {
    let base = Instant::now();
    let mut out = vec![0.0f32; mic.len()];
    let mut facts = Vec::new();
    for b in 0..mic.len() / BLOCK {
        let r = b * BLOCK..(b + 1) * BLOCK;
        let capture = base + Duration::from_millis(10 * b as u64);
        let play = capture + Duration::from_secs_f64(far_lead_ms.max(0.0) / 1000.0);
        let play = if far_lead_ms < 0.0 {
            capture - Duration::from_secs_f64(-far_lead_ms / 1000.0)
        } else {
            play
        };
        let mut reference = [0.0f32; BLOCK];
        reference.copy_from_slice(&far[r.clone()]);
        chain.push_reference(&reference, play);
        let mut block = [0.0f32; BLOCK];
        block.copy_from_slice(&mic[r.clone()]);
        facts.push(chain.process(&mut block, capture));
        out[r].copy_from_slice(&block);
    }
    (out, facts)
}

/// ERLE per 250 ms window where the echo is active (within 30 dB of its loudest window), from
/// `from_s` to `to_s`: (time, dB).
pub fn erle_trace(echo: &[f32], out: &[f32], from_s: f64, to_s: f64) -> Vec<(f64, f64)> {
    let w = (0.25 * FS) as usize;
    let pe: Vec<f64> = echo.chunks(w).map(power).collect();
    let max = pe.iter().cloned().fold(0.0, f64::max);
    out.chunks(w)
        .enumerate()
        .filter_map(|(k, o)| {
            let t = k as f64 * 0.25;
            (t >= from_s && t + 0.25 <= to_s && pe[k] > max * 1e-3)
                .then(|| (t, db(pe[k]) - db(power(o))))
        })
        .collect()
}

pub fn mean(v: &[(f64, f64)]) -> f64 {
    v.iter().map(|x| x.1).sum::<f64>() / v.len().max(1) as f64
}

/// The first time from which every window of the next second reaches `target` dB.
pub fn converged(trace: &[(f64, f64)], target: f64) -> Option<f64> {
    (0..trace.len()).map(|i| trace[i].0).find(|&t0| {
        let next: Vec<&(f64, f64)> = trace
            .iter()
            .filter(|(t, _)| *t >= t0 && *t < t0 + 1.0)
            .collect();
        next.len() >= 3 && next.iter().all(|(_, e)| *e >= target)
    })
}

/// Output level over clean near speech, dB, in the 50 ms frames of `range` (s) where the near
/// talker is active and stands 6 dB over what else is at the microphone. The output is first
/// moved back by `lag` samples.
pub fn near_kept_db(
    near: &[f32],
    interference: &[f32],
    out: &[f32],
    lag: usize,
    from_s: f64,
    to_s: f64,
) -> f64 {
    let f = 2400;
    let (a, b) = ((from_s * FS) as usize / f, (to_s * FS) as usize / f);
    let nmax = near.chunks(f).map(power).fold(0.0, f64::max);
    let (mut pn, mut po) = (0.0, 0.0);
    for k in a..b {
        let r = k * f..(k + 1) * f;
        let n = power(&near[r.clone()]);
        if n < nmax * 1e-3 || n < 4.0 * power(&interference[r.clone()]) {
            continue;
        }
        let ro = r.start + lag..(r.end + lag).min(out.len());
        pn += n;
        po += power(&out[ro]);
    }
    db(po) - db(pn)
}

/// The settings with every stage off but those named.
pub fn only(echo: bool, noise: bool, agc: bool) -> Settings {
    Settings {
        echo_cancellation: echo,
        noise_suppression: noise,
        gain_control: agc,
        ..Settings::default()
    }
}
