//! Opens and closes streams over and over and prints the process's threads and handles before
//! and after, for leaks. Waits `--wait-after` seconds at the end so the OS's own objects can be
//! counted from outside while the process still lives.
//!
//!   cargo run --example cycles -- [--count 200] [--kind input|output|both] [--device <id>]
//!     [--hold-ms 20] [--wait-after 0]

mod common;

use std::time::{Duration, Instant};

use audio_capture_core::{open_input, open_output, Device, InputConfig, OutputConfig};
use common::Args;

fn main() {
  let args = Args::from_env();
  let count: usize = args.parse("--count", 200);
  let kind = args.value("--kind").unwrap_or_else(|| "both".into());
  let device = Device::parse(&args.value("--device").unwrap_or_default());
  let output_device = Device::parse(&args.value("--output-device").unwrap_or_else(|| device.to_string()));
  let hold = Duration::from_millis(args.parse("--hold-ms", 20));
  let wait_after: f64 = args.parse("--wait-after", 0.0);

  let mut opens = Vec::new();
  let mut closes = Vec::new();
  let mut cycle = |n: usize| {
    if kind == "input" || kind == "both" {
      let at = Instant::now();
      let mut stream = open_input(InputConfig { device: device.clone(), ..InputConfig::default() }, |_| {}, |_| {})
        .unwrap_or_else(|e| panic!("cycle {n}: open_input: {e}"));
      opens.push(at.elapsed());
      std::thread::sleep(hold);
      let at = Instant::now();
      stream.stop();
      closes.push(at.elapsed());
    }
    if kind == "output" || kind == "both" {
      let at = Instant::now();
      let mut stream = open_output(OutputConfig { device: output_device.clone(), ..OutputConfig::default() }, |_| {}, |_| {})
        .unwrap_or_else(|e| panic!("cycle {n}: open_output: {e}"));
      opens.push(at.elapsed());
      std::thread::sleep(hold);
      let at = Instant::now();
      stream.stop();
      closes.push(at.elapsed());
    }
  };
  // The first opens load what the OS loads once per process.
  for n in 0..3 {
    cycle(n);
  }
  std::thread::sleep(Duration::from_millis(500));
  let before = common::process_counts();
  println!("before: {} threads, {} handles", before.0, before.1);
  for n in 0..count {
    cycle(n);
  }
  std::thread::sleep(Duration::from_millis(500));
  let after = common::process_counts();
  println!("after {count} cycles of {kind}: {} threads, {} handles", after.0, after.1);
  println!("{}", common::describe("open", &opens));
  println!("{}", common::describe("close", &closes));
  println!("leak: {} threads, {} handles", after.0 as i64 - before.0 as i64, after.1 as i64 - before.1 as i64);
  if wait_after > 0.0 {
    println!("waiting {wait_after} s (pid {})", std::process::id());
    std::thread::sleep(Duration::from_secs_f64(wait_after));
  }
}
