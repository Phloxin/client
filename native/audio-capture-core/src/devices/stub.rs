//! No device backend on this system: no devices, and a watch that says so once.

use std::sync::mpsc::Sender;
use std::thread;

use super::DeviceList;

pub fn list() -> Result<DeviceList, String> {
  Ok(DeviceList::default())
}

pub fn spawn_watch(ready: Sender<Result<(), String>>, mut on_change: impl FnMut(DeviceList) + Send + 'static) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    let _ = ready.send(Ok(()));
    on_change(DeviceList::default());
  })
}
