//! What the examples share: arguments, WAV files, timing statistics, a sine and its check, a
//! ring between two audio threads, and the process's thread and handle counts. Each example
//! uses a part.
#![allow(dead_code)]

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub const RATE: u32 = 48_000;

// ─── Arguments ───────────────────────────────────────────────────

/// `--name value` pairs and bare `--flag`s.
pub struct Args(Vec<String>);

impl Args {
  pub fn from_env() -> Args {
    Args(std::env::args().skip(1).collect())
  }

  pub fn value(&self, name: &str) -> Option<String> {
    let at = self.0.iter().position(|a| a == name)?;
    self.0.get(at + 1).cloned()
  }

  pub fn parse<T: std::str::FromStr>(&self, name: &str, default: T) -> T {
    match self.value(name) {
      None => default,
      Some(text) => text.parse().unwrap_or_else(|_| {
        eprintln!("{name}: cannot read '{text}'");
        std::process::exit(2)
      }),
    }
  }

  pub fn flag(&self, name: &str) -> bool {
    self.0.iter().any(|a| a == name)
  }
}

// ─── WAV ─────────────────────────────────────────────────────────

/// A 32-bit float WAV of interleaved `samples`.
pub fn wav_bytes(samples: &[f32], rate: u32, channels: u16) -> Vec<u8> {
  let data_len = (samples.len() * 4) as u32;
  let mut out = Vec::with_capacity(44 + samples.len() * 4);
  out.extend_from_slice(b"RIFF");
  out.extend_from_slice(&(36 + data_len).to_le_bytes());
  out.extend_from_slice(b"WAVEfmt ");
  out.extend_from_slice(&16u32.to_le_bytes());
  out.extend_from_slice(&3u16.to_le_bytes());
  out.extend_from_slice(&channels.to_le_bytes());
  out.extend_from_slice(&rate.to_le_bytes());
  out.extend_from_slice(&(rate * u32::from(channels) * 4).to_le_bytes());
  out.extend_from_slice(&(channels * 4).to_le_bytes());
  out.extend_from_slice(&32u16.to_le_bytes());
  out.extend_from_slice(b"data");
  out.extend_from_slice(&data_len.to_le_bytes());
  for s in samples {
    out.extend_from_slice(&s.to_le_bytes());
  }
  out
}

/// Rate, channels and interleaved samples of a 16-bit PCM or 32-bit float WAV.
pub fn wav_parse(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>), String> {
  if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
    return Err("not a WAV file".into());
  }
  let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
  let u32_at = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
  let mut format = None;
  let mut at = 12;
  while at + 8 <= bytes.len() {
    let len = u32_at(at + 4) as usize;
    let body = at + 8;
    let end = body.checked_add(len).filter(|e| *e <= bytes.len()).ok_or("a chunk runs past the end")?;
    match &bytes[at..at + 4] {
      b"fmt " if len >= 16 => {
        // WAVE_FORMAT_EXTENSIBLE keeps the real tag at the start of its subformat GUID.
        let tag = if u16_at(body) == 0xfffe && len >= 26 { u16_at(body + 24) } else { u16_at(body) };
        format = Some((tag, u16_at(body + 2), u32_at(body + 4), u16_at(body + 14)));
      }
      b"data" => {
        let (tag, channels, rate, bits) = format.ok_or("data before fmt")?;
        let data = &bytes[body..end];
        let samples = match (tag, bits) {
          (3, 32) => data.as_chunks::<4>().0.iter().map(|s| f32::from_le_bytes(*s)).collect(),
          (1, 16) => data.as_chunks::<2>().0.iter().map(|s| f32::from(i16::from_le_bytes(*s)) / 32768.0).collect(),
          _ => return Err(format!("format {tag} at {bits} bits is not 16-bit PCM or 32-bit float")),
        };
        return Ok((rate, channels, samples));
      }
      _ => {}
    }
    at = end + (len & 1);
  }
  Err("no data chunk".into())
}

// ─── Timing statistics ───────────────────────────────────────────

pub struct Stats {
  pub count: usize,
  pub mean: Duration,
  pub p99: Duration,
  pub worst: Duration,
}

pub fn stats(values: &[Duration]) -> Option<Stats> {
  if values.is_empty() {
    return None;
  }
  let mut sorted = values.to_vec();
  sorted.sort();
  let total: Duration = sorted.iter().sum();
  let p99 = sorted[((sorted.len() * 99).div_ceil(100)).saturating_sub(1)];
  Some(Stats { count: sorted.len(), mean: total / sorted.len() as u32, p99, worst: *sorted.last().unwrap() })
}

pub fn ms(d: Duration) -> String {
  format!("{:.3} ms", d.as_secs_f64() * 1000.0)
}

pub fn describe(what: &str, values: &[Duration]) -> String {
  match stats(values) {
    Some(s) => format!("{what}: n={} mean {} p99 {} worst {}", s.count, ms(s.mean), ms(s.p99), ms(s.worst)),
    None => format!("{what}: none"),
  }
}

/// The gaps between successive instants.
pub fn gaps(times: &[std::time::Instant]) -> Vec<Duration> {
  times.windows(2).map(|w| w[1].saturating_duration_since(w[0])).collect()
}

// ─── Sine ────────────────────────────────────────────────────────

pub fn db_to_amplitude(dbfs: f64) -> f32 {
  10f64.powf(dbfs / 20.0) as f32
}

pub struct SineCheck {
  /// Samples in the steady part checked (the onset and end trimmed).
  pub checked: usize,
  pub frequency: f64,
  pub peak_dbfs: f64,
  /// The largest break from a pure sine at the expected frequency, relative to its amplitude.
  pub worst_residual: f64,
  /// Samples whose break exceeds the tolerance: a lost or repeated sample shows up here.
  pub breaks: usize,
}

/// Checks one channel of `samples` for a steady sine of `expected` Hz: its frequency from the
/// zero crossings, its level from its RMS, its continuity from the second-order recurrence a
/// sine obeys, `x[n+1] = 2 cos(w) x[n] - x[n-1]`.
pub fn check_sine(samples: &[f32], rate: u32, expected: f64) -> Option<SineCheck> {
  let loud = |s: &f32| s.abs() > 1e-4;
  let first = samples.iter().position(loud)?;
  let last = samples.iter().rposition(loud)?;
  // 100ms off both ends: the onset, and the fade at the end.
  let trim = rate as usize / 10;
  if last < first + 3 * trim {
    return None;
  }
  let part = &samples[first + trim..last - trim];
  let rms = (part.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / part.len() as f64).sqrt();
  let amplitude = rms * std::f64::consts::SQRT_2;
  let mut crossings = Vec::new();
  for n in 1..part.len() {
    let (a, b) = (f64::from(part[n - 1]), f64::from(part[n]));
    if a < 0.0 && b >= 0.0 {
      crossings.push(n as f64 - 1.0 + (-a) / (b - a));
    }
  }
  let frequency = if crossings.len() >= 2 {
    (crossings.len() - 1) as f64 * f64::from(rate) / (crossings.last()? - crossings[0])
  } else {
    0.0
  };
  let k = 2.0 * (std::f64::consts::TAU * expected / f64::from(rate)).cos();
  let mut worst_residual = 0.0f64;
  let mut breaks = 0;
  for n in 1..part.len() - 1 {
    let r = (f64::from(part[n + 1]) - k * f64::from(part[n]) + f64::from(part[n - 1])).abs() / amplitude.max(1e-9);
    worst_residual = worst_residual.max(r);
    if r > 0.01 {
      breaks += 1;
    }
  }
  Some(SineCheck { checked: part.len(), frequency, peak_dbfs: 20.0 * amplitude.log10(), worst_residual, breaks })
}

/// Per window of `window` samples: its start in seconds, the frequency by zero crossings, and
/// its RMS level in dBFS.
pub fn windows(samples: &[f32], rate: u32, window: usize) -> Vec<(f64, f64, f64)> {
  samples
    .chunks(window.max(2))
    .enumerate()
    .map(|(n, part)| {
      let crossings = part.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
      let rms = (part.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / part.len() as f64).sqrt();
      let seconds = part.len() as f64 / f64::from(rate);
      ((n * window) as f64 / f64::from(rate), crossings as f64 / seconds, 20.0 * rms.max(1e-10).log10())
    })
    .collect()
}

pub fn channel(samples: &[f32], channels: usize, which: usize) -> Vec<f32> {
  samples.iter().skip(which).step_by(channels).copied().collect()
}

// ─── A ring from one audio thread to another ─────────────────────

/// One writer, one reader, no locks. Frames that do not fit are dropped; a read past what was
/// written gives silence.
pub struct Ring {
  buf: Box<[UnsafeCell<f32>]>,
  written: AtomicUsize,
  read: AtomicUsize,
}

// SAFETY: the writer only touches slots past `written` and the reader only slots before it,
// each published by the atomics.
unsafe impl Sync for Ring {}

impl Ring {
  pub fn new(samples: usize) -> Ring {
    Ring { buf: (0..samples).map(|_| UnsafeCell::new(0.0)).collect(), written: AtomicUsize::new(0), read: AtomicUsize::new(0) }
  }

  pub fn len(&self) -> usize {
    self.written.load(Ordering::Acquire) - self.read.load(Ordering::Acquire)
  }

  /// From the writing thread only. The samples written.
  pub fn write(&self, samples: &[f32]) -> usize {
    let written = self.written.load(Ordering::Relaxed);
    let room = self.buf.len() - (written - self.read.load(Ordering::Acquire));
    let n = samples.len().min(room);
    for (i, s) in samples[..n].iter().enumerate() {
      // SAFETY: a slot the reader has finished with.
      unsafe { *self.buf[(written + i) % self.buf.len()].get() = *s };
    }
    self.written.store(written + n, Ordering::Release);
    n
  }

  /// From the reading thread only. The samples read; the rest of `out` is left alone.
  pub fn read(&self, out: &mut [f32]) -> usize {
    let read = self.read.load(Ordering::Relaxed);
    let n = out.len().min(self.written.load(Ordering::Acquire) - read);
    for (i, s) in out[..n].iter_mut().enumerate() {
      // SAFETY: a slot the writer has published.
      *s = unsafe { *self.buf[(read + i) % self.buf.len()].get() };
    }
    self.read.store(read + n, Ordering::Release);
    n
  }

  /// Samples read so far.
  pub fn total_read(&self) -> usize {
    self.read.load(Ordering::Acquire)
  }
}

// ─── The process's threads and handles ───────────────────────────

/// (threads, open handles: file descriptors on Linux, kernel handles on Windows).
#[cfg(target_os = "linux")]
pub fn process_counts() -> (usize, usize) {
  let count = |dir: &str| std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
  (count("/proc/self/task"), count("/proc/self/fd"))
}

#[cfg(target_os = "windows")]
pub fn process_counts() -> (usize, usize) {
  use windows::Win32::Foundation::CloseHandle;
  use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
  use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
  let me = std::process::id();
  let mut threads = 0;
  let mut handles = 0u32;
  // SAFETY: a snapshot walked and closed here; the count of this process's handles.
  unsafe {
    if let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) {
      let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
      if Thread32First(snapshot, &mut entry).is_ok() {
        loop {
          if entry.th32OwnerProcessID == me {
            threads += 1;
          }
          if Thread32Next(snapshot, &mut entry).is_err() {
            break;
          }
        }
      }
      let _ = CloseHandle(snapshot);
    }
    let _ = GetProcessHandleCount(GetCurrentProcess(), &mut handles);
  }
  (threads, handles as usize)
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn process_counts() -> (usize, usize) {
  (0, 0)
}

pub fn print_devices(list: &audio_capture_core::DeviceList) {
  for (title, devices) in [("inputs", &list.inputs), ("outputs", &list.outputs)] {
    println!("{title}:");
    for d in devices {
      println!("  {}", device_line(d));
    }
  }
}

pub fn device_line(d: &audio_capture_core::DeviceInfo) -> String {
  let mut marks = Vec::new();
  if d.is_default {
    marks.push("default".to_string());
  }
  if d.is_default_communications {
    marks.push("communications".to_string());
  }
  if let Some(rate) = d.sample_rate {
    marks.push(format!("{rate} Hz"));
  }
  if let Some(channels) = d.channels {
    marks.push(format!("{channels} ch"));
  }
  if let Some(p) = d.engine_periods {
    marks.push(format!("engine periods default {} fundamental {} min {} max {} at {} Hz", p.default, p.fundamental, p.min, p.max, p.rate));
  }
  format!("{} [{}] {{{}}}", d.name, marks.join(", "), d.id)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_float_wav_reads_back_as_written() {
    let samples = [0.0f32, 0.5, -0.5, 1.0, -1.0, 0.25];
    let bytes = wav_bytes(&samples, 48_000, 2);
    assert_eq!(bytes.len(), 44 + 24);
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 24);
    assert_eq!(wav_parse(&bytes), Ok((48_000, 2, samples.to_vec())));
  }

  #[test]
  fn a_16_bit_wav_with_extra_chunks_and_an_odd_chunk_reads_as_floats() {
    let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
    // An odd-sized chunk before fmt, padded to even.
    bytes.extend_from_slice(b"LIST\x03\0\0\0abc\0");
    bytes.extend_from_slice(b"fmt \x10\0\0\0");
    for v in [1u16, 1] {
      bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes.extend_from_slice(&44_100u32.to_le_bytes());
    bytes.extend_from_slice(&88_200u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data\x06\0\0\0");
    for v in [16384i16, -32768, 0] {
      bytes.extend_from_slice(&v.to_le_bytes());
    }
    assert_eq!(wav_parse(&bytes), Ok((44_100, 1, vec![0.5, -1.0, 0.0])));
    assert!(wav_parse(b"RIFF\0\0\0\0WAVE").is_err());
    assert!(wav_parse(b"nope").is_err());
  }

  #[test]
  fn statistics_of_block_gaps() {
    let ms = |n: u64| Duration::from_millis(n);
    let mut gaps: Vec<Duration> = vec![ms(10); 99];
    gaps.push(ms(30));
    let s = stats(&gaps).unwrap();
    assert_eq!((s.count, s.p99, s.worst), (100, ms(10), ms(30)));
    assert_eq!(s.mean, Duration::from_micros(10_200));
    assert!(stats(&[]).is_none());
  }

  #[test]
  fn a_clean_sine_passes_and_a_dropped_sample_is_a_break() {
    let amp = db_to_amplitude(-20.0);
    let sine: Vec<f32> = (0..48_000).map(|n| amp * (std::f64::consts::TAU * 1000.0 * n as f64 / 48_000.0).sin() as f32).collect();
    let check = check_sine(&sine, 48_000, 1000.0).unwrap();
    assert!((check.frequency - 1000.0).abs() < 0.01, "{}", check.frequency);
    assert!((check.peak_dbfs + 20.0).abs() < 0.01, "{}", check.peak_dbfs);
    assert_eq!(check.breaks, 0);
    let mut dropped = sine.clone();
    dropped.remove(24_000);
    let check = check_sine(&dropped, 48_000, 1000.0).unwrap();
    assert!(check.breaks > 0 && check.worst_residual > 0.01);
    assert!(check_sine(&[0.0; 1000], 48_000, 1000.0).is_none());
  }

  #[test]
  fn the_ring_hands_samples_over_in_order_and_drops_what_does_not_fit() {
    let ring = Ring::new(4);
    assert_eq!(ring.write(&[1.0, 2.0, 3.0]), 3);
    let mut out = [0.0; 2];
    assert_eq!(ring.read(&mut out), 2);
    assert_eq!(out, [1.0, 2.0]);
    assert_eq!(ring.write(&[4.0, 5.0, 6.0, 7.0]), 3);
    let mut out = [9.0; 5];
    assert_eq!(ring.read(&mut out), 4);
    assert_eq!(out, [3.0, 4.0, 5.0, 6.0, 9.0]);
    assert_eq!((ring.len(), ring.total_read()), (0, 6));
  }
}
