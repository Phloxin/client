//! WASAPI endpoints: the active render and capture endpoints, their names and formats from their
//! property stores, the console and communications defaults, and IAudioClient3's engine periods.
//! Changes come from an IMMNotificationClient.
//!
//! Every call here runs on a thread of its own in the multithreaded apartment, whatever the
//! caller's thread has joined.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;

use windows::core::{implement, Result as WinResult, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
  eCapture, eCommunications, eConsole, eRender, EDataFlow, ERole, IAudioClient3, IMMDevice, IMMDeviceEnumerator,
  IMMEndpoint, IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, DEVICE_STATE, DEVICE_STATE_ACTIVE,
  PKEY_AudioEngine_DeviceFormat,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc, PROPVARIANT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::Variant::VT_BLOB;

use super::{wave_format_rate_channels, DeviceInfo, DeviceList, Direction, EnginePeriods};
use crate::windows::init_com;
use crate::Waker;

// ─── Small owned things ──────────────────────────────────────────

/// An event handle, closed when the last owner lets it go.
pub(crate) struct OwnedEvent(pub HANDLE);

// SAFETY: an event handle may be signalled and waited on from any thread.
unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}

impl OwnedEvent {
  /// An auto-reset event, unsignalled.
  pub fn new() -> Result<OwnedEvent, String> {
    // SAFETY: a new unnamed event with default security.
    unsafe { CreateEventW(None, false, false, None) }.map(OwnedEvent).map_err(|e| format!("event: {e}"))
  }

  pub fn set(&self) {
    // SAFETY: a handle this owns.
    unsafe {
      let _ = SetEvent(self.0);
    }
  }
}

impl Drop for OwnedEvent {
  fn drop(&mut self) {
    // SAFETY: a handle this owns, closed once.
    unsafe {
      let _ = CloseHandle(self.0);
    }
  }
}

/// A COM-allocated wide string as a String, freed.
///
/// # Safety
/// `text` is null or a NUL-terminated wide string from CoTaskMemAlloc that nothing else frees.
unsafe fn take_string(text: PWSTR) -> Option<String> {
  if text.is_null() {
    return None;
  }
  // SAFETY: the caller's promise.
  let out = unsafe { text.to_string() }.ok();
  unsafe { CoTaskMemFree(Some(text.0 as *const _)) };
  out
}

pub(crate) fn enumerator() -> Result<IMMDeviceEnumerator, String> {
  // SAFETY: COM is initialized on this thread by the caller.
  unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| format!("device enumerator: {e}"))
}

pub(crate) fn device_id(device: &IMMDevice) -> Option<String> {
  // SAFETY: GetId hands over a string for the caller to free.
  unsafe { device.GetId().ok().and_then(|id| take_string(id)) }
}

pub(crate) fn device_by_id(enumerator: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice, String> {
  // SAFETY: a plain COM call with a wide string that outlives it.
  unsafe { enumerator.GetDevice(&HSTRING::from(id)) }.map_err(|e| format!("no audio device '{id}': {e}"))
}

pub(crate) fn default_device(enumerator: &IMMDeviceEnumerator, flow: EDataFlow, role: ERole) -> Option<IMMDevice> {
  // SAFETY: a plain COM call.
  unsafe { enumerator.GetDefaultAudioEndpoint(flow, role) }.ok()
}

pub(crate) fn is_active(device: &IMMDevice) -> bool {
  // SAFETY: a plain COM call.
  unsafe { device.GetState() }.is_ok_and(|state| state == DEVICE_STATE_ACTIVE)
}

/// Whether the endpoint renders (`eRender`) or captures.
pub(crate) fn flow_of(device: &IMMDevice) -> Option<EDataFlow> {
  use windows::core::Interface;
  // SAFETY: plain COM calls.
  unsafe { device.cast::<IMMEndpoint>().ok()?.GetDataFlow().ok() }
}

/// A property's value read from an endpoint's store, cleared when it goes: the `windows` crate's
/// PROPVARIANT does not clear itself on drop, so the string or blob it holds would leak with every
/// read.
struct PropValue(PROPVARIANT);

impl PropValue {
  fn read(device: &IMMDevice, key: &PROPERTYKEY) -> Option<PropValue> {
    // SAFETY: plain COM calls; the value is the caller's to clear, which `Drop` does.
    unsafe {
      let store = device.OpenPropertyStore(STGM_READ).ok()?;
      store.GetValue(key).ok().map(PropValue)
    }
  }
}

impl Drop for PropValue {
  fn drop(&mut self) {
    // SAFETY: a value GetValue filled in, cleared once.
    unsafe {
      let _ = PropVariantClear(&mut self.0);
    }
  }
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
  let value = PropValue::read(device, &PKEY_Device_FriendlyName)?;
  // SAFETY: the string PropVariantToStringAlloc makes is freed by take_string; `value` is
  // cleared when it goes, on every path.
  unsafe { take_string(PropVariantToStringAlloc(&value.0).ok()?) }
}

/// The format the audio engine runs the device at: rate and channels.
fn device_format(device: &IMMDevice) -> Option<(u32, u16)> {
  let value = PropValue::read(device, &PKEY_AudioEngine_DeviceFormat)?;
  // SAFETY: the blob is read only while `value` holds it, and only when the variant says it is a
  // blob; `value` is cleared when it goes, on every path.
  unsafe {
    let inner = &value.0.Anonymous.Anonymous;
    if inner.vt != VT_BLOB {
      return None;
    }
    let blob = inner.Anonymous.blob;
    if blob.pBlobData.is_null() {
      return None;
    }
    wave_format_rate_channels(std::slice::from_raw_parts(blob.pBlobData, blob.cbSize as usize))
  }
}

/// What IAudioClient3 offers for the device's mix format.
pub(crate) fn engine_periods(device: &IMMDevice) -> Option<EnginePeriods> {
  // SAFETY: plain COM calls; the mix format is freed once read.
  unsafe {
    let client: IAudioClient3 = device.Activate(CLSCTX_ALL, None).ok()?;
    let format = client.GetMixFormat().ok()?;
    if format.is_null() {
      return None;
    }
    let rate = (*format).nSamplesPerSec;
    let (mut default, mut fundamental, mut min, mut max) = (0u32, 0u32, 0u32, 0u32);
    let got = client.GetSharedModeEnginePeriod(format, &mut default, &mut fundamental, &mut min, &mut max);
    CoTaskMemFree(Some(format as *const _));
    got.ok()?;
    Some(EnginePeriods { default, fundamental, min, max, rate })
  }
}

// ─── Listing ─────────────────────────────────────────────────────

fn read(enumerator: &IMMDeviceEnumerator) -> Result<DeviceList, String> {
  let mut list = DeviceList::default();
  for (flow, direction) in [(eCapture, Direction::Input), (eRender, Direction::Output)] {
    let console = default_device(enumerator, flow, eConsole).and_then(|d| device_id(&d));
    let communications = default_device(enumerator, flow, eCommunications).and_then(|d| device_id(&d));
    // SAFETY: plain COM calls.
    let collection = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }.map_err(|e| format!("endpoints: {e}"))?;
    let count = unsafe { collection.GetCount() }.map_err(|e| format!("endpoint count: {e}"))?;
    for n in 0..count {
      let Ok(device) = (unsafe { collection.Item(n) }) else { continue };
      let Some(id) = device_id(&device) else { continue };
      let format = device_format(&device);
      let info = DeviceInfo {
        name: friendly_name(&device).unwrap_or_else(|| id.clone()),
        direction,
        is_default: console.as_deref() == Some(id.as_str()),
        is_default_communications: communications.as_deref() == Some(id.as_str()),
        sample_rate: format.map(|f| f.0),
        channels: format.map(|f| f.1),
        engine_periods: engine_periods(&device),
        id,
      };
      match direction {
        Direction::Input => list.inputs.push(info),
        Direction::Output => list.outputs.push(info),
      }
    }
  }
  Ok(list.sorted())
}

pub fn list() -> Result<DeviceList, String> {
  thread::spawn(|| {
    init_com();
    read(&enumerator()?)
  })
  .join()
  .unwrap_or_else(|_| Err("device listing thread panicked".into()))
}

// ─── Notifications ───────────────────────────────────────────────

/// What the OS told. An endpoint id is as the OS gave it, UTF-16 without its terminator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice<'a> {
  /// The default for this flow and role changed, to the endpoint `id` (none: no default now).
  Default(EDataFlow, ERole, Option<&'a [u16]>),
  /// The endpoint `id` came, went, or changed state; `gone` when it went or is no longer active.
  Device { id: Option<&'a [u16]>, gone: bool },
  /// A device's name or engine format changed.
  Property,
}

/// The id a notification names, without copying it.
///
/// # Safety
/// `id` is null or a NUL-terminated wide string that outlives the borrow (the OS's argument for
/// the length of the call).
unsafe fn wide(id: &PCWSTR) -> Option<&[u16]> {
  // SAFETY: the caller's promise.
  (!id.is_null()).then(|| unsafe { id.as_wide() })
}

/// Hands each notification to a function, on the thread the OS calls it on. That function must
/// only signal, or decide something quickly from what it is told: the OS's notification thread
/// may not block.
#[implement(IMMNotificationClient)]
struct Notifier(Box<dyn for<'a> Fn(Notice<'a>) + Send + Sync>);

impl IMMNotificationClient_Impl for Notifier_Impl {
  fn OnDeviceStateChanged(&self, id: &PCWSTR, state: DEVICE_STATE) -> WinResult<()> {
    // SAFETY: the OS's argument, read during the call.
    (self.0)(Notice::Device { id: unsafe { wide(id) }, gone: state != DEVICE_STATE_ACTIVE });
    Ok(())
  }

  fn OnDeviceAdded(&self, id: &PCWSTR) -> WinResult<()> {
    // SAFETY: as above.
    (self.0)(Notice::Device { id: unsafe { wide(id) }, gone: false });
    Ok(())
  }

  fn OnDeviceRemoved(&self, id: &PCWSTR) -> WinResult<()> {
    // SAFETY: as above.
    (self.0)(Notice::Device { id: unsafe { wide(id) }, gone: true });
    Ok(())
  }

  fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> WinResult<()> {
    // SAFETY: as above.
    (self.0)(Notice::Default(flow, role, unsafe { wide(id) }));
    Ok(())
  }

  fn OnPropertyValueChanged(&self, _id: &PCWSTR, key: &PROPERTYKEY) -> WinResult<()> {
    // Many properties change often (levels, jack states); only these are in the list.
    let is = |k: &PROPERTYKEY| k.fmtid == key.fmtid && k.pid == key.pid;
    if is(&PKEY_Device_FriendlyName) || is(&PKEY_AudioEngine_DeviceFormat) {
      (self.0)(Notice::Property);
    }
    Ok(())
  }
}

/// A notifier registered with an enumerator, unregistered when dropped.
pub(crate) struct Registration {
  enumerator: IMMDeviceEnumerator,
  client: IMMNotificationClient,
}

impl Registration {
  pub fn new(enumerator: &IMMDeviceEnumerator, on: impl for<'a> Fn(Notice<'a>) + Send + Sync + 'static) -> Result<Registration, String> {
    let client: IMMNotificationClient = Notifier(Box::new(on)).into();
    // SAFETY: a plain COM call; the client stays alive in the registration.
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.map_err(|e| format!("device notifications: {e}"))?;
    Ok(Registration { enumerator: enumerator.clone(), client })
  }
}

impl Drop for Registration {
  fn drop(&mut self) {
    // SAFETY: the client registered in `new`.
    unsafe {
      let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
    }
  }
}

pub fn spawn_watch(
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  ready: Sender<Result<(), String>>,
  on_change: impl FnMut(DeviceList) + Send + 'static,
) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    init_com();
    if let Err(e) = run_watch(&stop_flag, &waker, &ready, on_change) {
      let _ = ready.send(Err(e));
    }
    waker.clear();
  })
}

fn run_watch(
  stop_flag: &AtomicBool,
  waker: &Waker,
  ready: &Sender<Result<(), String>>,
  mut on_change: impl FnMut(DeviceList),
) -> Result<(), String> {
  let enumerator = enumerator()?;
  let stop = Arc::new(OwnedEvent::new()?);
  let change = Arc::new(OwnedEvent::new()?);
  let notified = change.clone();
  let _registration = Registration::new(&enumerator, move |_| notified.set())?;
  let mut last = read(&enumerator)?;
  on_change(last.clone());
  let _ = ready.send(Ok(()));
  let wake = stop.clone();
  waker.set(move || wake.set());
  while !stop_flag.load(Ordering::SeqCst) {
    // SAFETY: handles these own.
    let woke = unsafe { WaitForMultipleObjects(&[stop.0, change.0], false, INFINITE) };
    if woke == WAIT_OBJECT_0 || stop_flag.load(Ordering::SeqCst) {
      break;
    }
    // A device brings several notifications at once (state, defaults, properties): they are read
    // once they have settled.
    // SAFETY: a handle this owns.
    let stopped = unsafe { windows::Win32::System::Threading::WaitForSingleObject(stop.0, 100) } == WAIT_OBJECT_0;
    if stopped {
      break;
    }
    if let Ok(list) = read(&enumerator) {
      if list != last {
        last = list.clone();
        on_change(list);
      }
    }
  }
  waker.clear();
  Ok(())
}
