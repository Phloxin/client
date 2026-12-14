//! No stream backend on this system: opening fails.

use std::thread;

use super::{Audio, Spawn};

pub fn spawn(spawn: Spawn, audio: Audio) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    drop(audio);
    let _ = spawn.ready.send(Err("audio devices are not supported on this system".into()));
  })
}
