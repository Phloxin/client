// The audio settings page while native voice carries the microphone (lib/soup/nativeVoice.js):
// what the page tells the voice process, which session it reads, and what its device menus list.
// Pure, so that it can be tested without a window.
import { nativeChainSettings, nativeOpusProfile } from '../lib/soup/nativeVoiceCall.js'

export const DEFAULT_DEVICE = 'default'

const SPEECH_LEVEL_MAX = 100

// The chain's settings (PROTOCOL.md, `open_voice.settings`) for the app's microphone settings:
// soup's one mapping, the same a call's process gets. Under Hi-Fi the voice process leaves echo
// cancellation, noise suppression and gain control out by itself.
export const nativeMicSettings = (mic) => nativeChainSettings(mic)

// The microphone profile the settings ask for, as `opus` names it.
export const nativeMicProfile = (mic) => nativeOpusProfile(mic)

// A value on the speech-level scale (0 to 100); 0 for anything that is not a number.
export function speechLevel(value) {
  const number = Number(value)
  if (!Number.isFinite(number)) return 0
  return Math.min(SPEECH_LEVEL_MAX, Math.max(0, number))
}

// The fields of `next` whose value differs from `previous`'s, or null when none does.
export function changedFields(previous, next) {
  let changed = null
  for (const [name, value] of Object.entries(next)) {
    if (previous?.[name] === value) continue
    changed ??= {}
    changed[name] = value
  }
  return changed
}

// The stored device of one side, `"default"` when none is stored.
export function storedDevice(id) {
  return typeof id === 'string' && id !== '' ? id : DEFAULT_DEVICE
}

// What the page shows and drives:
//   'pending'   main has not said yet whether native voice is on: nothing is opened
//   'native'    the voice process: the call's while one is open, else a preview of the page's own
//   'chromium'  the browser's path, as when native voice did not exist
// A call is shown on the path that carries it, whatever the setting says now: the browser's
// while the browser holds the microphone (the native call fell back, or it started before the
// setting), else the native one. Out of a call, native voice off or without a sidecar, or a
// preview that could not open, are the browser's.
//   status         nativeVoiceStatus()'s answer, or null before it came
//   inCall         soup's micInCall(): the microphone is in a call, on either path
//   browserCall    the browser's microphone capture of a call (getRawMicStream()), or null
//   nativeCall     the window's open native call session, or null
//   previewFailed  a preview of this page could not open or failed
export function audioPageMode({ status, inCall, browserCall, nativeCall, previewFailed }) {
  if (browserCall) return 'chromium'
  if (inCall || nativeCall) return 'native'
  if (status == null) return 'pending'
  if (status.enabled !== true || status.available !== true) return 'chromium'
  if (previewFailed) return 'chromium'
  return 'native'
}

// Whether openNativeVoicePreview failed because the window's one voice process is taken: by a
// call (no preview opens while one is open, and a call starting closes a preview still opening;
// the call's session is then what to show), or by a preview still starting or still exiting (the
// page shown again, or Hi-Fi switched, before the last one was gone). None is a failure: the
// page asks again a little later. Only for an open the page did not cancel itself.
export function previewBusy(error) {
  const message = String(error?.message ?? '')
  return (
    /^native voice: a (call|preview) is (already )?open$/.test(message) ||
    message.includes('a voice process is already open for this window') ||
    /^native voice did not open \((it|native voice) was closed\)$/.test(message)
  )
}

// The entries of one device menu, from one side (`inputs` or `outputs`) of the voice process's
// lists ({ id, name, default }), and the stored choice:
//   options      [{ value, label }]: "Default Device" first, naming the OS's default device when
//                the list has one; a stored device the list does not have, marked unavailable;
//                then every device by the OS's name, in the list's order
//   unavailable  whether the stored device is missing from the list (the default plays then)
// `list` is null while the lists are being asked for: a stored device is shown as stored, with
// nothing said about whether it is there.
//   chosenId    the stored device id, or "default"
//   chosenName  the name stored with it, if any
export function deviceMenu(list, chosenId, chosenName) {
  const devices = Array.isArray(list) ? list.filter(isDevice) : []
  const osDefault = devices.find((device) => device.default === true)
  const options = [
    {
      value: DEFAULT_DEVICE,
      label: osDefault ? `Default Device (${deviceLabel(osDefault)})` : 'Default Device'
    }
  ]
  const chosen = storedDevice(chosenId)
  const listed = chosen === DEFAULT_DEVICE || devices.some((device) => device.id === chosen)
  const unavailable = Array.isArray(list) && !listed
  if (!listed) {
    const name = typeof chosenName === 'string' && chosenName !== '' ? chosenName : 'Saved device'
    options.push({ value: chosen, label: unavailable ? `${name} (unavailable)` : name })
  }
  for (const device of devices) options.push({ value: device.id, label: deviceLabel(device) })
  return { options, unavailable }
}

// The name stored with a choice: the list's name for it, else the one stored before for the same
// device, else none.
export function deviceName(list, id, stored) {
  if (storedDevice(id) === DEFAULT_DEVICE) return undefined
  const found = Array.isArray(list)
    ? list.find((device) => isDevice(device) && device.id === id)
    : null
  if (found) return deviceLabel(found)
  return stored?.id === id ? stored.name : undefined
}

function isDevice(device) {
  return device != null && typeof device.id === 'string' && device.id !== ''
}

function deviceLabel(device) {
  return typeof device.name === 'string' && device.name.trim() !== '' ? device.name : device.id
}
