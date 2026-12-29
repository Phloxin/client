//! Prints the input and output devices, then each change as it happens, until Ctrl-C (or
//! `--for <seconds>`).
//!
//!   cargo run --example devices [-- --for 30]
//!   cargo run --example devices -- --reads 300 [--every 200]

mod common;

use std::collections::HashMap;
use std::time::Duration;

use audio_capture_core::{list_devices, watch_devices, DeviceInfo, DeviceList};
use common::{device_line, print_devices, Args};

/// What changed from `before` to `after`, a line each.
fn changes(before: &DeviceList, after: &DeviceList) -> Vec<String> {
  let index = |list: &DeviceList| -> HashMap<(String, bool), DeviceInfo> {
    let tag = |d: &DeviceInfo, input: bool| ((d.id.clone(), input), d.clone());
    list.inputs.iter().map(|d| tag(d, true)).chain(list.outputs.iter().map(|d| tag(d, false))).collect()
  };
  let (was, now) = (index(before), index(after));
  let side = |input: bool| if input { "input" } else { "output" };
  let mut lines = Vec::new();
  for (key, d) in &now {
    match was.get(key) {
      None => lines.push(format!("+ {} {}", side(key.1), device_line(d))),
      Some(old) if old != d => lines.push(format!("~ {} {}", side(key.1), device_line(d))),
      _ => {}
    }
  }
  for (key, d) in &was {
    if !now.contains_key(key) {
      lines.push(format!("- {} {}", side(key.1), device_line(d)));
    }
  }
  lines.sort();
  lines
}

fn main() {
  let args = Args::from_env();
  match list_devices() {
    Ok(list) => print_devices(&list),
    Err(e) => {
      eprintln!("list_devices: {e}");
      std::process::exit(1);
    }
  }
  // `--reads <n>`: read the whole list n more times, `--every <ms>` apart (default 200), each read
  // as a watch's re-read after a notification does, then end. For watching the process's handles
  // and memory from outside while it runs.
  if let Some(reads) = args.value("--reads").and_then(|s| s.parse::<u64>().ok()) {
    let every = Duration::from_millis(args.parse("--every", 200));
    println!("pid {}: {reads} reads, {} ms apart", std::process::id(), every.as_millis());
    for n in 1..=reads {
      std::thread::sleep(every);
      if let Err(e) = list_devices() {
        eprintln!("read {n}: {e}");
        std::process::exit(1);
      }
      if n % 50 == 0 {
        println!("{n} reads");
      }
    }
    return;
  }
  let mut last: Option<DeviceList> = None;
  let watch = watch_devices(move |list| {
    match &last {
      None => println!("watching ({} inputs, {} outputs)", list.inputs.len(), list.outputs.len()),
      Some(before) => {
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        println!("change at {}.{:03}:", at.as_secs(), at.subsec_millis());
        for line in changes(before, &list) {
          println!("  {line}");
        }
      }
    }
    last = Some(list);
  });
  let mut watch = match watch {
    Ok(watch) => watch,
    Err(e) => {
      eprintln!("watch_devices: {e}");
      std::process::exit(1);
    }
  };
  match args.value("--for").and_then(|s| s.parse::<f64>().ok()) {
    Some(seconds) => std::thread::sleep(Duration::from_secs_f64(seconds)),
    None => loop {
      std::thread::sleep(Duration::from_secs(3600));
    },
  }
  watch.stop();
}
