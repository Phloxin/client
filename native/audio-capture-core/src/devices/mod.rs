//! The OS's audio devices: the microphones and outputs it offers, which of them is the default,
//! and word when either changes. PipeWire nodes on Linux, WASAPI endpoints on Windows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use crate::Waker;

#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod stub;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
  Input,
  Output,
}

/// What IAudioClient3 says a device's shared-mode engine can run at, in frames at `rate` (the
/// device's mix rate). Windows only; nothing here asks for less than the default period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnginePeriods {
  pub default: u32,
  pub fundamental: u32,
  pub min: u32,
  pub max: u32,
  pub rate: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
  /// Survives a restart, so it can be kept in settings: the PipeWire node name, the WASAPI
  /// endpoint id.
  pub id: String,
  /// For people.
  pub name: String,
  pub direction: Direction,
  /// The desktop's default for ordinary use.
  pub is_default: bool,
  /// Windows' default communications device; on Linux, which has none, the same as `is_default`.
  pub is_default_communications: bool,
  /// The device's own rate and channels, where the OS says.
  pub sample_rate: Option<u32>,
  pub channels: Option<u16>,
  pub engine_periods: Option<EnginePeriods>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceList {
  pub inputs: Vec<DeviceInfo>,
  pub outputs: Vec<DeviceInfo>,
}

impl DeviceList {
  pub fn default_input(&self) -> Option<&DeviceInfo> {
    self.inputs.iter().find(|d| d.is_default)
  }

  pub fn default_output(&self) -> Option<&DeviceInfo> {
    self.outputs.iter().find(|d| d.is_default)
  }

  /// The device with `id`, input or output.
  pub fn find(&self, id: &str) -> Option<&DeviceInfo> {
    self.inputs.iter().chain(&self.outputs).find(|d| d.id == id)
  }

  /// In a fixed order (by name, then id), so two lists of the same devices compare equal.
  #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
  pub(crate) fn sorted(mut self) -> DeviceList {
    for list in [&mut self.inputs, &mut self.outputs] {
      list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    }
    self
  }
}

/// The devices now. PipeWire not answering within 5 s is an error.
pub fn list_devices() -> Result<DeviceList, String> {
  #[cfg(target_os = "linux")]
  {
    linux::list()
  }
  #[cfg(target_os = "windows")]
  {
    windows::list()
  }
  #[cfg(not(any(target_os = "linux", target_os = "windows")))]
  {
    stub::list()
  }
}

/// Following the devices. `on_change` is called on the watch's own thread, first with the list
/// as it is at the start, then with the whole new list each time a device comes or goes or a
/// default changes. Stops when stopped or dropped.
pub struct DeviceWatch {
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  join: Option<thread::JoinHandle<()>>,
}

impl DeviceWatch {
  pub fn stop(&mut self) {
    self.stop_flag.store(true, Ordering::SeqCst);
    self.waker.wake();
    if let Some(join) = self.join.take() {
      let _ = join.join();
    }
  }
}

impl Drop for DeviceWatch {
  fn drop(&mut self) {
    self.stop();
  }
}

/// Starts following the devices. The OS tells of each change; nothing here polls. An OS that does
/// not start the watch within 5 s (a PipeWire that stopped answering included) is an error.
pub fn watch_devices(on_change: impl FnMut(DeviceList) + Send + 'static) -> Result<DeviceWatch, String> {
  let stop_flag = Arc::new(AtomicBool::new(false));
  let waker = Waker::default();
  let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
  #[cfg(target_os = "linux")]
  let join = linux::spawn_watch(stop_flag.clone(), waker.clone(), ready_tx, on_change);
  #[cfg(target_os = "windows")]
  let join = windows::spawn_watch(stop_flag.clone(), waker.clone(), ready_tx, on_change);
  #[cfg(not(any(target_os = "linux", target_os = "windows")))]
  let join = stub::spawn_watch(ready_tx, on_change);
  let mut watch = DeviceWatch { stop_flag, waker, join: Some(join) };
  match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
    Ok(Ok(())) => Ok(watch),
    Ok(Err(e)) => {
      watch.stop();
      Err(e)
    }
    Err(_) => {
      watch.stop();
      Err("device watch did not start".into())
    }
  }
}

// ─── Helpers the backends share ──────────────────────────────────

/// The node name in a PipeWire default-device metadata value, `{ "name": "alsa_output.x" }`.
/// `None` for anything else.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn metadata_name(value: &str) -> Option<String> {
  let rest = value.trim().strip_prefix('{')?;
  let at = rest.find("\"name\"")?;
  let rest = rest[at + "\"name\"".len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
  let mut name = String::new();
  let mut chars = rest.chars();
  loop {
    match chars.next()? {
      '"' => break,
      '\\' => match chars.next()? {
        'n' => name.push('\n'),
        't' => name.push('\t'),
        'u' => {
          let hex: String = chars.by_ref().take(4).collect();
          name.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
        }
        other => name.push(other),
      },
      c => name.push(c),
    }
  }
  (!name.is_empty()).then_some(name)
}

/// Rate and channel count from a WAVEFORMATEX (or WAVEFORMATEXTENSIBLE, which begins with one)
/// as the bytes of a property blob: channels at offset 2, rate at 4, little-endian.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn wave_format_rate_channels(bytes: &[u8]) -> Option<(u32, u16)> {
  if bytes.len() < 16 {
    return None;
  }
  let channels = u16::from_le_bytes([bytes[2], bytes[3]]);
  let rate = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
  (channels > 0 && rate > 0).then_some((rate, channels))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_default_device_name_is_read_from_its_metadata_json() {
    assert_eq!(metadata_name(r#"{"name":"alsa_output.pci-0000_00_1f.3.analog-stereo"}"#).as_deref(), Some("alsa_output.pci-0000_00_1f.3.analog-stereo"));
    assert_eq!(metadata_name(r#" { "name" : "a b" } "#).as_deref(), Some("a b"));
    // Escapes as JSON writes them.
    assert_eq!(metadata_name(r#"{"name":"q\"uote\\dé"}"#).as_deref(), Some("q\"uote\\d\u{e9}"));
    // Other keys before it.
    assert_eq!(metadata_name(r#"{"x":1,"name":"n"}"#).as_deref(), Some("n"));
    for bad in ["", "alsa_output", "{}", r#"{"name":""}"#, r#"{"name":"open"#, r#"{"name":5}"#] {
      assert_eq!(metadata_name(bad), None, "{bad}");
    }
  }

  #[test]
  fn rate_and_channels_are_read_from_a_wave_format_blob() {
    // WAVE_FORMAT_EXTENSIBLE, 2 channels, 48000 Hz, then the rest of the structure.
    let mut blob = vec![0xfe, 0xff, 2, 0, 0x80, 0xbb, 0, 0];
    blob.extend_from_slice(&[0; 32]);
    assert_eq!(wave_format_rate_channels(&blob), Some((48_000, 2)));
    // 44100 Hz mono PCM, a bare WAVEFORMATEX.
    let pcm = [1, 0, 1, 0, 0x44, 0xac, 0, 0, 0x88, 0x58, 1, 0, 2, 0, 16, 0];
    assert_eq!(wave_format_rate_channels(&pcm), Some((44_100, 1)));
    assert_eq!(wave_format_rate_channels(&pcm[..15]), None);
    assert_eq!(wave_format_rate_channels(&[0; 18]), None);
  }

  #[test]
  fn a_list_is_ordered_by_name_whatever_order_the_os_gave() {
    let device = |id: &str, name: &str| DeviceInfo {
      id: id.into(),
      name: name.into(),
      direction: Direction::Input,
      is_default: id == "b",
      is_default_communications: false,
      sample_rate: None,
      channels: None,
      engine_periods: None,
    };
    let list = DeviceList { inputs: vec![device("c", "zed"), device("b", "Alpha"), device("a", "alpha")], outputs: vec![] }.sorted();
    let ids: Vec<&str> = list.inputs.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(list.default_input().map(|d| d.id.as_str()), Some("b"));
    assert_eq!(list.default_output(), None);
    assert_eq!(list.find("c").map(|d| d.name.as_str()), Some("zed"));
  }
}
