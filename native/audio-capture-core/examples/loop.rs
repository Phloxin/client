//! Plays what it records, for a check by ear, then prints the round trip the two streams' stated
//! latencies add up to and the one their time stamps measure.
//!
//!   cargo run --example loop -- [--in default|communications|<id>] [--out default|<id>]
//!     [--seconds 10] [--period 480]

mod common;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_capture_core::{open_input, open_output, Device, InputConfig, OutputConfig};
use common::{describe, ms, Args, Ring, RATE};

fn main() {
  let args = Args::from_env();
  let input = Device::parse(&args.value("--in").unwrap_or_default());
  let output = Device::parse(&args.value("--out").unwrap_or_default());
  let seconds: f64 = args.parse("--seconds", 10.0);
  let period: u32 = args.parse("--period", 480);

  // Stereo frames from the microphone's thread to the output's, half a second of room.
  let ring = Arc::new(Ring::new(RATE as usize));
  let dropped = Arc::new(AtomicUsize::new(0));
  // The capture time of the first frame recorded, as nanoseconds after `base` plus one.
  let base = Instant::now();
  let first_capture = Arc::new(AtomicU64::new(0));
  let round_trips = Arc::new(Mutex::new(Vec::<Duration>::with_capacity((seconds * 1000.0) as usize + 1000)));

  let (ring_in, dropped_in, first_in) = (ring.clone(), dropped.clone(), first_capture.clone());
  let mut stereo = vec![0.0f32; period as usize * 2];
  let mut mic = open_input(
    InputConfig { device: input.clone(), channels: 1, period_frames: period },
    move |block| {
      if first_in.load(Ordering::Relaxed) == 0 {
        let at = block.capture_time.saturating_duration_since(base).as_nanos() as u64 + 1;
        first_in.store(at, Ordering::Relaxed);
      }
      for (frame, s) in stereo.as_chunks_mut::<2>().0.iter_mut().zip(block.samples) {
        frame[0] = *s;
        frame[1] = *s;
      }
      let written = ring_in.write(&stereo);
      dropped_in.fetch_add(stereo.len() - written, Ordering::Relaxed);
    },
    |event| eprintln!("input event: {event:?}"),
  )
  .unwrap_or_else(|e| {
    eprintln!("open_input on {input}: {e}");
    std::process::exit(1)
  });

  let (ring_out, trips) = (ring.clone(), round_trips.clone());
  let mut started = false;
  let underflows = Arc::new(AtomicUsize::new(0));
  let underflows_out = underflows.clone();
  let mut speaker = open_output(
    OutputConfig { device: output.clone(), requested_os_period_frames: period },
    move |block| {
      // Start once a period is waiting, then play on.
      if !started && ring_out.len() < period as usize * 2 {
        return;
      }
      started = true;
      let frame = ring_out.total_read() / 2;
      let read = ring_out.read(block.samples);
      if read < block.samples.len() {
        underflows_out.fetch_add(1, Ordering::Relaxed);
      }
      let first = first_capture.load(Ordering::Relaxed);
      if first > 0 {
        let captured = base + Duration::from_nanos(first - 1) + Duration::from_secs_f64(frame as f64 / f64::from(RATE));
        if let Ok(mut trips) = trips.lock() {
          trips.push(block.play_time.saturating_duration_since(captured));
        }
      }
    },
    |event| eprintln!("output event: {event:?}"),
  )
  .unwrap_or_else(|e| {
    eprintln!("open_output on {output}: {e}");
    std::process::exit(1)
  });

  println!("looping {input} -> {output} for {seconds} s");
  std::thread::sleep(Duration::from_secs_f64(seconds));
  let (in_info, out_info) = (mic.info(), speaker.info());
  speaker.stop();
  mic.stop();

  let show = |d: Option<Duration>| d.map_or("?".into(), ms);
  let period_ms = |f: Option<u32>| f.map(|f| Duration::from_secs_f64(f64::from(f) / f64::from(RATE)));
  println!("input: {} OS period {} stated latency {} xruns {}", in_info.device_id.as_deref().unwrap_or("?"), show(period_ms(in_info.os_period_frames)), show(in_info.latency), in_info.xruns);
  println!("output: {} OS period {} stated latency {} underruns {}", out_info.device_id.as_deref().unwrap_or("?"), show(period_ms(out_info.os_period_frames)), show(out_info.latency), out_info.xruns);
  match (in_info.latency, out_info.latency) {
    (Some(a), Some(b)) => println!("round trip the stated latencies add up to: {}", ms(a + b)),
    _ => println!("round trip the stated latencies add up to: not known"),
  }
  println!("{}", describe("round trip by the time stamps (play time - capture time)", &round_trips.lock().unwrap()));
  println!("ring: {} samples dropped, {} pulls short", dropped.load(Ordering::Relaxed), underflows.load(Ordering::Relaxed));
}
