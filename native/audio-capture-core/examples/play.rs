//! Plays a sine (or a 48kHz WAV) to a device, then prints the period the OS granted, the latency
//! it states, the timing of the pulls and the underruns.
//!
//!   cargo run --example play -- [--device default|communications|<id>] [--seconds 3]
//!     [--freq 1000] [--level -30] [--wav file.wav] [--period 480] [--loopback-check]
//!
//! `--loopback-check` also records what is played, two ways, and checks the sine in each: the
//! existing per-application capture of this process, and an input opened on the output device
//! itself (its loopback or monitor).

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_capture_core::{open_input, open_output, CaptureMode, Device, InputConfig, OutputConfig, OUTPUT_CHANNELS};
use common::{channel, check_sine, db_to_amplitude, describe, gaps, ms, wav_parse, Args, RATE};

#[derive(Default)]
struct Log {
  arrivals: Vec<Instant>,
  frames: Vec<usize>,
  leads: Vec<Duration>,
  play_steps_off: Vec<Duration>,
  last_play: Option<(Instant, usize)>,
}

fn print_sine(what: &str, samples: &[f32], hz: f64) {
  match check_sine(&channel(samples, 2, 0), RATE, hz) {
    Some(s) => println!(
      "{what}: {} samples checked, {:.3} Hz, {:.2} dBFS peak, worst break {:.2e}, breaks {}",
      s.checked, s.frequency, s.peak_dbfs, s.worst_residual, s.breaks
    ),
    None => println!("{what}: no steady sine found ({} samples)", samples.len()),
  }
}

fn main() {
  let args = Args::from_env();
  let device = Device::parse(&args.value("--device").unwrap_or_default());
  let seconds: f64 = args.parse("--seconds", 3.0);
  let freq: f64 = args.parse("--freq", 1000.0);
  let level: f64 = args.parse("--level", -30.0);
  let period: u32 = args.parse("--period", 480);
  let loopback_check = args.flag("--loopback-check");

  // The source: a WAV's frames as stereo, else a sine.
  let wav: Option<Vec<f32>> = args.value("--wav").map(|path| {
    let bytes = std::fs::read(&path).unwrap_or_else(|e| {
      eprintln!("{path}: {e}");
      std::process::exit(1)
    });
    let (rate, channels, samples) = wav_parse(&bytes).unwrap_or_else(|e| {
      eprintln!("{path}: {e}");
      std::process::exit(1)
    });
    if rate != RATE || !(1..=2).contains(&channels) {
      eprintln!("{path}: {rate} Hz, {channels} channels: only 48kHz mono or stereo is played");
      std::process::exit(1);
    }
    if channels == 1 { samples.iter().flat_map(|s| [*s, *s]).collect() } else { samples }
  });
  let amplitude = db_to_amplitude(level);
  let step = std::f64::consts::TAU * freq / f64::from(RATE);
  let mut phase = 0.0f64;
  let mut at = 0usize;

  let pulls = (seconds * 1000.0) as usize + 1000;
  let log = Arc::new(Mutex::new(Log {
    arrivals: Vec::with_capacity(pulls),
    frames: Vec::with_capacity(pulls),
    leads: Vec::with_capacity(pulls),
    play_steps_off: Vec::with_capacity(pulls),
    last_play: None,
  }));
  let writer = log.clone();
  let opened = Instant::now();
  let mut stream = open_output(
    OutputConfig { device: device.clone(), requested_os_period_frames: period },
    move |block| {
      let now = Instant::now();
      let frames = block.frames();
      match &wav {
        Some(samples) => {
          for frame in block.samples.as_chunks_mut::<2>().0 {
            if at + 1 < samples.len() {
              frame.copy_from_slice(&samples[at..at + 2]);
              at += 2;
            }
          }
        }
        None => {
          for frame in block.samples.as_chunks_mut::<2>().0 {
            let s = amplitude * phase.sin() as f32;
            frame[0] = s;
            frame[1] = s;
            phase = (phase + step) % std::f64::consts::TAU;
          }
        }
      }
      // Uncontended: the main thread reads only after the stream has stopped.
      let Ok(mut log) = writer.lock() else { return };
      log.arrivals.push(now);
      log.frames.push(frames);
      log.leads.push(block.play_time.saturating_duration_since(now));
      // Successive pulls should be stamped as far apart as the frames between them.
      if let Some((last, last_frames)) = log.last_play {
        let expected = last + Duration::from_secs_f64(last_frames as f64 / f64::from(RATE));
        let off = if block.play_time > expected { block.play_time - expected } else { expected - block.play_time };
        log.play_steps_off.push(off);
      }
      log.last_play = Some((block.play_time, frames));
    },
    |event| eprintln!("event: {event:?}"),
  )
  .unwrap_or_else(|e| {
    eprintln!("open_output on {device}: {e}");
    std::process::exit(1)
  });
  println!("opened on {device} in {}", ms(opened.elapsed()));

  // The checks' recordings, stereo at 48kHz.
  let app_audio = Arc::new(Mutex::new(Vec::<f32>::new()));
  let tap_audio = Arc::new(Mutex::new(Vec::<f32>::new()));
  let mut checks = None;
  if loopback_check {
    let app_writer = app_audio.clone();
    let app = audio_capture_core::start(
      CaptureMode::App(vec![std::process::id().to_string()]),
      move |pcm| app_writer.lock().unwrap().extend_from_slice(&pcm.samples),
      |e| eprintln!("app capture: {e}"),
    );
    let tap_writer = tap_audio.clone();
    let output_id = stream.info().device_id;
    let tap = output_id.clone().ok_or_else(|| "the output's device is not known".to_string()).and_then(|id| {
      open_input(
        InputConfig { device: Device::Id(id), channels: 2, period_frames: 480 },
        move |block| tap_writer.lock().unwrap().extend_from_slice(block.samples),
        |event| eprintln!("tap event: {event:?}"),
      )
    });
    println!(
      "loopback check: app capture {}, device tap on {:?} {}",
      app.as_ref().map_or_else(|e| format!("failed: {e}"), |c| format!("on {}", c.backend())),
      output_id,
      tap.as_ref().map_or_else(|e| format!("failed: {e}"), |_| "open".into())
    );
    checks = Some((app, tap));
  }

  std::thread::sleep(Duration::from_secs_f64(seconds));
  let info = stream.info();
  let stopping = Instant::now();
  stream.stop();
  let stopped = stopping.elapsed();
  // The fade has gone out; let the recordings take in the end.
  if let Some((app, tap)) = checks.take() {
    std::thread::sleep(Duration::from_millis(300));
    drop(app);
    drop(tap);
  }

  let log = log.lock().unwrap();
  println!("device: {}", info.device_id.as_deref().unwrap_or("?"));
  println!(
    "period: requested {period} frames, OS period granted {} ({})",
    info.os_period_frames.map_or("?".into(), |f| f.to_string()),
    info.os_period_frames.map_or("?".into(), |f| ms(Duration::from_secs_f64(f64::from(f) / f64::from(RATE))))
  );
  println!("stated latency: {}", info.latency.map_or("?".into(), ms));
  println!("realtime thread: {:?}, underruns {}", info.realtime, info.xruns);
  let (min, max) = log.frames.iter().fold((usize::MAX, 0), |(lo, hi), f| (lo.min(*f), hi.max(*f)));
  println!(
    "pulls: {} ({:.3} s of audio, {} to {} frames each, {} channels), stop took {}",
    log.frames.len(),
    log.frames.iter().sum::<usize>() as f64 / f64::from(RATE),
    min,
    max,
    OUTPUT_CHANNELS,
    ms(stopped)
  );
  println!("{}", describe("gap between pulls", &gaps(&log.arrivals)));
  println!("{}", describe("lead (play time - now)", &log.leads));
  println!("{}", describe("play time step off its frames", &log.play_steps_off));
  if loopback_check {
    print_sine("app capture", &app_audio.lock().unwrap(), freq);
    print_sine("device tap", &tap_audio.lock().unwrap(), freq);
  }
}
