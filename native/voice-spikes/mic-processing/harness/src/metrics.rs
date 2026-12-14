//! Measurements on processed output against the known components of the input.

use crate::dsp::{self, db, power, FS};
use rustfft::{num_complex::Complex32, FftPlanner};

/// Output lag in samples that best lines `out` up with `reference`, searched in
/// 0..=max_lag through FFT cross-correlation.
pub fn estimate_lag(out: &[f32], reference: &[f32], max_lag: usize) -> usize {
    let n = out.len().min(reference.len());
    let size = (2 * n).next_power_of_two();
    let mut planner = FftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(size);
    let inv = planner.plan_fft_inverse(size);
    let mut a: Vec<Complex32> = (0..size).map(|i| Complex32::new(if i < n { out[i] } else { 0.0 }, 0.0)).collect();
    let mut b: Vec<Complex32> = (0..size).map(|i| Complex32::new(if i < n { reference[i] } else { 0.0 }, 0.0)).collect();
    fwd.process(&mut a);
    fwd.process(&mut b);
    for (x, y) in a.iter_mut().zip(&b) {
        *x *= y.conj();
    }
    inv.process(&mut a);
    (0..=max_lag).max_by(|&i, &j| a[i].re.partial_cmp(&a[j].re).unwrap()).unwrap()
}

/// `out` moved earlier by `lag` samples, zero-padded at the end.
pub fn align(out: &[f32], lag: usize) -> Vec<f32> {
    let mut v = out[lag.min(out.len())..].to_vec();
    v.resize(out.len(), 0.0);
    v
}

pub const ERLE_WIN: usize = FS / 4; // 250 ms

/// ERLE per 250 ms window over `range`: echo power at the microphone over output
/// power. None where the echo is not active (more than 30 dB under its active
/// level).
pub fn erle_trace(echo: &[f32], out: &[f32], range: (usize, usize)) -> Vec<(f64, Option<f64>)> {
    let lvl = dsp::active_level_db(&echo[range.0..range.1]);
    let mut v = Vec::new();
    let mut s = range.0;
    while s + ERLE_WIN <= range.1 {
        let pe = power(&echo[s..s + ERLE_WIN]);
        let po = power(&out[s..s + ERLE_WIN]);
        let t = s as f64 / FS as f64;
        v.push((t, if db(pe) > lvl - 30.0 { Some(db(pe) - db(po)) } else { None }));
        s += ERLE_WIN;
    }
    v
}

pub fn mean_active(trace: &[(f64, Option<f64>)], from_s: f64, to_s: f64) -> Option<f64> {
    let xs: Vec<f64> = trace.iter().filter(|(t, _)| *t >= from_s && *t < to_s).filter_map(|(_, e)| *e).collect();
    (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
}

/// Seconds after `from_s` until ERLE reaches `target` dB and holds it: every
/// active window in the following 1 s is at or above target (at least 2 active).
pub fn convergence_time(trace: &[(f64, Option<f64>)], from_s: f64, target: f64) -> Option<f64> {
    for (i, &(t, e)) in trace.iter().enumerate() {
        if t < from_s || e.is_none() {
            continue;
        }
        let next: Vec<f64> = trace[i..].iter().take_while(|(tt, _)| *tt < t + 1.0).filter_map(|(_, e)| *e).collect();
        if next.len() >= 2 && next.iter().all(|&x| x >= target) {
            return Some(t - from_s);
        }
    }
    None
}

/// Output level (dBFS) over the windows where the echo is active, from `from_s`.
pub fn residual_level(echo: &[f32], out: &[f32], range: (usize, usize), from_s: f64) -> f64 {
    let lvl = dsp::active_level_db(&echo[range.0..range.1]);
    let mut acc = 0.0;
    let mut n = 0;
    let mut s = range.0.max((from_s * FS as f64) as usize);
    while s + ERLE_WIN <= range.1 {
        if db(power(&echo[s..s + ERLE_WIN])) > lvl - 30.0 {
            acc += power(&out[s..s + ERLE_WIN]);
            n += 1;
        }
        s += ERLE_WIN;
    }
    db(acc / n.max(1) as f64)
}

const SPEECH_FRAME: usize = FS / 50; // 20 ms

/// Frames (20 ms) of `range` where the clean speech is within 25 dB of its active level.
fn active_frames(clean: &[f32], range: (usize, usize), within_db: f64) -> Vec<(usize, usize)> {
    let lvl = dsp::active_level_db(&clean[range.0..range.1]);
    let mut v = Vec::new();
    let mut s = range.0;
    while s + SPEECH_FRAME <= range.1 {
        if db(power(&clean[s..s + SPEECH_FRAME])) > lvl - within_db {
            v.push((s, s + SPEECH_FRAME));
        }
        s += SPEECH_FRAME;
    }
    v
}

/// Gain of the clean component in the output, by projection over the active
/// frames: the part of the output correlated with the clean speech, so residual
/// echo and noise do not count. Returned as attenuation in dB (positive = quieter).
pub fn speech_attenuation(clean: &[f32], out: &[f32], range: (usize, usize)) -> f64 {
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for (a, b) in active_frames(clean, range, 25.0) {
        for i in a..b {
            num += clean[i] as f64 * out[i] as f64;
            den += (clean[i] as f64).powi(2);
        }
    }
    -20.0 * (num / den).max(1e-10).log10()
}

/// Output-over-clean energy in the active frames, dB (includes residual echo/noise).
pub fn energy_ratio(clean: &[f32], out: &[f32], range: (usize, usize)) -> f64 {
    let (mut pc, mut po) = (0.0, 0.0);
    for (a, b) in active_frames(clean, range, 25.0) {
        pc += power(&clean[a..b]);
        po += power(&out[a..b]);
    }
    db(po) - db(pc)
}

/// Log-spectral distance (dB) between output and clean speech, 1024-point
/// frames where the clean speech is active, 100 Hz - 12 kHz; each frame's
/// spectra are floored 50 dB under the clean frame's peak bin.
pub fn lsd(clean: &[f32], out: &[f32], range: (usize, usize)) -> f64 {
    let n = 1024;
    let hop = 512;
    let c = dsp::stft_power(&clean[range.0..range.1], n, hop);
    let o = dsp::stft_power(&out[range.0..range.1], n, hop);
    let lo = 100 * n / FS;
    let hi = 12_000 * n / FS;
    let lvl = dsp::active_level_db(&clean[range.0..range.1]);
    let mut acc = 0.0;
    let mut cnt = 0;
    for (fi, (cf, of)) in c.iter().zip(&o).enumerate() {
        let s = fi * hop + range.0;
        if db(power(&clean[s..s + n])) < lvl - 20.0 {
            continue;
        }
        let peak = cf[lo..hi].iter().fold(0.0f32, |m, &v| m.max(v)) as f64;
        let floor = peak * 1e-5;
        let mut d2 = 0.0;
        for k in lo..hi {
            let a = 10.0 * (cf[k] as f64).max(floor).log10();
            let b = 10.0 * (of[k] as f64).max(floor).log10();
            d2 += (a - b).powi(2);
        }
        acc += (d2 / (hi - lo) as f64).sqrt();
        cnt += 1;
    }
    if cnt == 0 {
        f64::NAN
    } else {
        acc / cnt as f64
    }
}

/// Scale-invariant SDR (dB) of `est` against `clean` over `range`.
pub fn si_sdr(clean: &[f32], est: &[f32], range: (usize, usize)) -> f64 {
    let (mut cc, mut ce) = (0.0f64, 0.0f64);
    for i in range.0..range.1 {
        cc += (clean[i] as f64).powi(2);
        ce += clean[i] as f64 * est[i] as f64;
    }
    let a = ce / cc;
    let (mut ps, mut pn) = (0.0f64, 0.0f64);
    for i in range.0..range.1 {
        let t = a * clean[i] as f64;
        ps += t * t;
        pn += (est[i] as f64 - t).powi(2);
    }
    db(ps) - db(pn)
}

/// Noise attenuation (dB) where the clean speech is absent (frames more than 40 dB
/// under its active level): microphone power over output power.
pub fn pause_attenuation(clean: &[f32], mic: &[f32], out: &[f32], range: (usize, usize)) -> f64 {
    let lvl = dsp::active_level_db(&clean[range.0..range.1]);
    let (mut pm, mut po) = (0.0, 0.0);
    let mut s = range.0;
    while s + SPEECH_FRAME <= range.1 {
        if db(power(&clean[s..s + SPEECH_FRAME])) < lvl - 40.0 {
            pm += power(&mic[s..s + SPEECH_FRAME]);
            po += power(&out[s..s + SPEECH_FRAME]);
        }
        s += SPEECH_FRAME;
    }
    db(pm) - db(po)
}

pub struct AgcResult {
    pub first_turn_db: f64,
    pub last_turn_db: f64,
    pub turn_levels: Vec<f64>,
    pub settle_s: Option<f64>,
    pub pause_noise_in_db: f64,
    pub pause_noise_out_first_db: Vec<f64>,
    pub pause_noise_out_last_db: Vec<f64>,
    pub clipped: usize,
}

/// AGC scene layout: 5 s turns, 3 s pauses (see signals::agc_scene).
pub fn agc(clean: &[f32], mic: &[f32], out: &[f32]) -> AgcResult {
    let turn = crate::signals::secs(5.0);
    let pause = crate::signals::secs(3.0);
    let mut turns = Vec::new();
    let mut pauses = Vec::new();
    let mut t = 0;
    while t < clean.len() {
        let e = (t + turn).min(clean.len());
        turns.push((t, e));
        if e + pause <= clean.len() {
            pauses.push((e, e + pause));
        }
        t = e + pause;
    }
    let turn_levels: Vec<f64> = turns.iter().map(|&(a, b)| dsp::active_level_db(&out[a..b])).collect();
    let last = *turn_levels.last().unwrap();
    // Settling: 1 s windows of output during speech, first one within 2 dB of the last turn's level.
    let mut settle = None;
    'outer: for &(a, b) in &turns {
        let mut s = a;
        while s + FS <= b {
            let l = dsp::active_level_db(&out[s..s + FS]);
            if (l - last).abs() <= 2.0 {
                settle = Some(s as f64 / FS as f64);
                break 'outer;
            }
            s += FS / 10;
        }
    }
    let half = FS / 2;
    let skip = (0.3 * FS as f64) as usize;
    let pin: f64 = pauses.iter().map(|&(a, b)| power(&mic[a + skip..b])).sum::<f64>() / pauses.len().max(1) as f64;
    AgcResult {
        first_turn_db: turn_levels[0],
        last_turn_db: last,
        turn_levels,
        settle_s: settle,
        pause_noise_in_db: db(pin),
        pause_noise_out_first_db: pauses.iter().map(|&(a, _)| dsp::rms_db(&out[a + skip..a + skip + half])).collect(),
        pause_noise_out_last_db: pauses.iter().map(|&(_, b)| dsp::rms_db(&out[b - half..b])).collect(),
        clipped: out.iter().filter(|v| v.abs() >= 0.999).count(),
    }
}

const TF_N: usize = 1024;
const TF_HOP: usize = 512;

fn tf_bins() -> (usize, usize) {
    (100 * TF_N / FS, 12_000 * TF_N / FS)
}

/// Attenuation (dB, positive = quieter) of the clean speech in the output,
/// phase-insensitive: power of the output over power of the clean speech in the
/// time-frequency cells where the clean speech is active and at least 6 dB above
/// the interference (echo + noise) at the microphone. Band-split pipelines change
/// phase (filter banks, high-pass filters), which waveform correlation would
/// count as attenuation.
pub fn speech_attenuation_tf(clean: &[f32], interference: &[f32], out: &[f32], range: (usize, usize)) -> f64 {
    let s = dsp::stft_power(&clean[range.0..range.1], TF_N, TF_HOP);
    let i = dsp::stft_power(&interference[range.0..range.1], TF_N, TF_HOP);
    let y = dsp::stft_power(&out[range.0..range.1], TF_N, TF_HOP);
    let (lo, hi) = tf_bins();
    let lvl = dsp::active_level_db(&clean[range.0..range.1]);
    let (mut ps, mut py) = (0.0f64, 0.0f64);
    for f in 0..s.len().min(y.len()) {
        let st = range.0 + f * TF_HOP;
        if db(power(&clean[st..st + TF_N])) < lvl - 25.0 {
            continue;
        }
        let peak = s[f][lo..hi].iter().fold(0.0f32, |m, &v| m.max(v));
        for k in lo..hi {
            if s[f][k] > 4.0 * i[f][k] && s[f][k] > peak * 1e-4 {
                ps += s[f][k] as f64;
                py += y[f][k] as f64;
            }
        }
    }
    db(ps) - db(py)
}

/// Spectral-magnitude SNR (dB) of `est` against `clean` over the whole range:
/// clean power over the power of the magnitude error, 100 Hz - 12 kHz.
/// Phase-insensitive counterpart of SI-SDR; counts residual noise in pauses
/// and speech distortion alike.
pub fn spectral_snr(clean: &[f32], est: &[f32], range: (usize, usize)) -> f64 {
    let s = dsp::stft_power(&clean[range.0..range.1], TF_N, TF_HOP);
    let y = dsp::stft_power(&est[range.0..range.1], TF_N, TF_HOP);
    let (lo, hi) = tf_bins();
    let (mut ps, mut pe) = (0.0f64, 0.0f64);
    for f in 0..s.len().min(y.len()) {
        for k in lo..hi {
            let a = (s[f][k] as f64).sqrt();
            let b = (y[f][k] as f64).sqrt();
            ps += a * a;
            pe += (a - b) * (a - b);
        }
    }
    db(ps) - db(pe)
}
