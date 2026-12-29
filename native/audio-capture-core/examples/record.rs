//! Records from a device to a 48kHz float WAV, then prints the period the OS granted, the latency
//! it states, and the timing of the blocks: the gaps between their arrivals, the steps between
//! their capture times, and their age on arrival.
//!
//!   cargo run --example record -- [--device default|communications|<id>] [--seconds 5]
//!     [--channels 1|2] [--period 480] [--out record.wav] [--check-sine <Hz>] [--windows <ms>]
//!
//! An output device's id records what it plays.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_capture_core::{open_input, Device, InputConfig};
use common::{channel, check_sine, describe, gaps, ms, wav_bytes, Args, RATE};

#[derive(Default)]
struct Log {
  arrivals: Vec<Instant>,
  captures: Vec<Instant>,
  ages: Vec<Duration>,
  samples: Vec<f32>,
  discontinuities: usize,
  wrong_sizes: usize,
}

fn main() {
  let args = Args::from_env();
  let device = Device::parse(&args.value("--device").unwrap_or_default());
  let seconds: f64 = args.parse("--seconds", 5.0);
  let channels: u16 = args.parse("--channels", 1);
  let period: u32 = args.parse("--period", 480);
  let out = args.value("--out").unwrap_or_else(|| "record.wav".into());

  let blocks = (seconds * f64::from(RATE) / f64::from(period)) as usize + 100;
  let log = Arc::new(Mutex::new(Log {
    arrivals: Vec::with_capacity(blocks),
    captures: Vec::with_capacity(blocks),
    ages: Vec::with_capacity(blocks),
    samples: Vec::with_capacity(blocks * period as usize * usize::from(channels)),
    ..Log::default()
  }));
  let writer = log.clone();
  let expected = period as usize * usize::from(channels);
  let config = InputConfig { device: device.clone(), channels, period_frames: period };
  let opened = Instant::now();
  let mut stream = open_input(
    config,
    move |block| {
      let now = Instant::now();
      // Uncontended: the main thread reads only after the stream has stopped.
      let Ok(mut log) = writer.lock() else { return };
      log.arrivals.push(now);
      log.captures.push(block.capture_time);
      log.ages.push(now.saturating_duration_since(block.capture_time));
      log.samples.extend_from_slice(block.samples);
      log.discontinuities += usize::from(block.discontinuity);
      log.wrong_sizes += usize::from(block.samples.len() != expected);
    },
    |event| eprintln!("event: {event:?}"),
  )
  .unwrap_or_else(|e| {
    eprintln!("open_input on {device}: {e}");
    std::process::exit(1)
  });
  println!("opened on {device} in {}", ms(opened.elapsed()));
  std::thread::sleep(Duration::from_secs_f64(seconds));
  let info = stream.info();
  let stopping = Instant::now();
  stream.stop();
  let stopped = stopping.elapsed();

  let log = log.lock().unwrap();
  println!("device: {}", info.device_id.as_deref().unwrap_or("?"));
  println!(
    "period: requested {period} frames, OS period granted {} ({})",
    info.os_period_frames.map_or("?".into(), |f| f.to_string()),
    info.os_period_frames.map_or("?".into(), |f| ms(Duration::from_secs_f64(f64::from(f) / f64::from(RATE))))
  );
  println!("stated latency: {}", info.latency.map_or("?".into(), ms));
  println!("realtime thread: {:?}, xruns {}, discontinuities {}, wrong-sized blocks {}", info.realtime, info.xruns, log.discontinuities, log.wrong_sizes);
  println!("blocks: {} ({:.3} s of audio), stop took {}", log.arrivals.len(), log.samples.len() as f64 / f64::from(channels) / f64::from(RATE), ms(stopped));
  println!("{}", describe("gap between block arrivals", &gaps(&log.arrivals)));
  println!("{}", describe("step between capture times", &gaps(&log.captures)));
  println!("{}", describe("age on arrival (now - capture time)", &log.ages));
  let peak = log.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
  println!("peak level: {:.1} dBFS", 20.0 * f64::from(peak.max(1e-10)).log10());

  if let Err(e) = std::fs::write(&out, wav_bytes(&log.samples, RATE, channels)) {
    eprintln!("write {out}: {e}");
  } else {
    println!("wrote {out}");
  }
  if let Some(window_ms) = args.value("--windows").and_then(|s| s.parse::<usize>().ok()) {
    let window = RATE as usize * window_ms / 1000;
    for (start, hz, db) in common::windows(&channel(&log.samples, usize::from(channels), 0), RATE, window) {
      println!("window {start:7.3} s: {hz:7.1} Hz {db:7.1} dBFS");
    }
  }
  if let Some(hz) = args.value("--check-sine").and_then(|s| s.parse::<f64>().ok()) {
    for c in 0..usize::from(channels) {
      match check_sine(&channel(&log.samples, usize::from(channels), c), RATE, hz) {
        Some(s) => println!(
          "sine ch{c}: {} samples checked, {:.3} Hz, {:.2} dBFS peak, worst break {:.2e}, breaks {}",
          s.checked, s.frequency, s.peak_dbfs, s.worst_residual, s.breaks
        ),
        None => println!("sine ch{c}: no steady sine found"),
      }
    }
  }
}
