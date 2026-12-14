// The audio settings page's native voice helpers (nativeVoiceAudio.js); the busy and failed
// previews through nativeVoice.js, main's voice host and the fake voice sidecar as a real process
// (main/fakeVoiceHarness.mjs).
//   node --test src/renderer/src/components/nativeVoiceAudio.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { callParams, createVoiceRig, previewParams } from '../../../main/fakeVoiceHarness.mjs'
import { setMicBody } from '../lib/soup/nativeVoice.js'
import {
  audioPageMode,
  changedFields,
  deviceMenu,
  deviceName,
  nativeMicProfile,
  nativeMicSettings,
  previewBusy,
  speechLevel,
  storedDevice
} from './nativeVoiceAudio.js'

// The app's defaults (context/SettingsContext.jsx DEFAULT_SETTINGS), the fields the chain reads.
const DEFAULTS = {
  echoCancellation: false,
  noiseSuppression: false,
  autoGainControl: false,
  useVolumeGate: false,
  volumeGateThreshold: 15,
  useRnnoise: true,
  hifiVoice: false
}

const YETI = { id: 'alsa_input.usb-Blue_Yeti-00.analog-stereo', name: 'Yeti Stereo Microphone' }
const BUILT_IN = {
  id: 'alsa_input.pci-0000_0c_00.4.analog-stereo',
  name: 'Starship/Matisse HD Audio Controller Analog Stereo'
}

test('the defaults ask the chain for AI noise suppression and nothing else', () => {
  assert.deepEqual(nativeMicSettings(DEFAULTS), {
    echo_cancellation: false,
    echo_reference: 'own',
    noise_suppression: 'rnnoise',
    gain_control: false,
    gate: false,
    gate_threshold: 15
  })
})

test('every field the chain takes is one set_mic accepts', () => {
  const settings = nativeMicSettings({ ...DEFAULTS, useVolumeGate: true, echoCancellation: true })
  assert.deepEqual(setMicBody(settings), settings)
})

test('noise suppression is AI, standard or off as the page keeps them', () => {
  const mode = (useRnnoise, noiseSuppression) =>
    nativeMicSettings({ ...DEFAULTS, useRnnoise, noiseSuppression }).noise_suppression
  assert.equal(mode(true, false), 'rnnoise')
  assert.equal(mode(false, true), 'standard')
  assert.equal(mode(false, false), 'off')
  // A stale save with both on reads as AI, as the browser path reads it.
  assert.equal(mode(true, true), 'rnnoise')
})

test('echo cancellation, gain control and the gate follow their switches', () => {
  const on = nativeMicSettings({
    ...DEFAULTS,
    echoCancellation: true,
    autoGainControl: true,
    useVolumeGate: true,
    volumeGateThreshold: 32
  })
  assert.equal(on.echo_cancellation, true)
  assert.equal(on.gain_control, true)
  assert.equal(on.gate, true)
  assert.equal(on.gate_threshold, 32)
})

test('a threshold out of the scale is held to 0 to 100', () => {
  assert.equal(nativeMicSettings({ ...DEFAULTS, volumeGateThreshold: 140 }).gate_threshold, 100)
  assert.equal(nativeMicSettings({ ...DEFAULTS, volumeGateThreshold: -3 }).gate_threshold, 0)
  assert.equal(nativeMicSettings({ ...DEFAULTS, volumeGateThreshold: 'x' }).gate_threshold, 0)
  assert.equal(speechLevel(41.7), 41.7)
})

test('Hi-Fi Voice is the hifi profile, anything else speech', () => {
  assert.equal(nativeMicProfile({ ...DEFAULTS, hifiVoice: true }), 'hifi')
  assert.equal(nativeMicProfile(DEFAULTS), 'speech')
  assert.equal(nativeMicProfile({}), 'speech')
})

test('only the fields that changed are sent', () => {
  const before = nativeMicSettings(DEFAULTS)
  assert.equal(changedFields(before, nativeMicSettings(DEFAULTS)), null)
  assert.deepEqual(
    changedFields(before, nativeMicSettings({ ...DEFAULTS, volumeGateThreshold: 30 })),
    { gate_threshold: 30 }
  )
  assert.deepEqual(
    changedFields(
      before,
      nativeMicSettings({
        ...DEFAULTS,
        useRnnoise: false,
        noiseSuppression: true,
        useVolumeGate: true
      })
    ),
    { noise_suppression: 'standard', gate: true }
  )
})

test('no stored device is the default', () => {
  assert.equal(storedDevice(undefined), 'default')
  assert.equal(storedDevice(''), 'default')
  assert.equal(storedDevice(YETI.id), YETI.id)
})

test('a call on the native path is shown natively whatever the setting says', () => {
  const nativeCall = { kind: 'call' }
  const off = { enabled: false, available: false }
  assert.equal(audioPageMode({ status: null, inCall: true }), 'native')
  assert.equal(audioPageMode({ status: off, inCall: true, previewFailed: true }), 'native')
  // The window's call session open before soup counts the call.
  assert.equal(audioPageMode({ status: off, inCall: false, nativeCall }), 'native')
})

test('a call on the browser path is the browser page whatever the setting says', () => {
  const on = { enabled: true, available: true }
  assert.equal(audioPageMode({ status: on, inCall: true, browserCall: {} }), 'chromium')
  // While a call moves between the paths, whichever holds the browser capture is shown.
  const nativeCall = { kind: 'call' }
  assert.equal(audioPageMode({ status: on, inCall: true, browserCall: {}, nativeCall }), 'chromium')
})

test('out of a call the page waits for main before it opens anything', () => {
  assert.equal(audioPageMode({ status: null, inCall: false }), 'pending')
})

test('out of a call, native voice off, without a sidecar, or failed is the browser page', () => {
  const on = { enabled: true, available: true }
  assert.equal(
    audioPageMode({ status: { enabled: false, available: false }, inCall: false }),
    'chromium'
  )
  assert.equal(
    audioPageMode({ status: { enabled: true, available: false }, inCall: false }),
    'chromium'
  )
  assert.equal(audioPageMode({ status: on, inCall: false, previewFailed: true }), 'chromium')
  assert.equal(audioPageMode({ status: on, inCall: false }), 'native')
})

test('a busy voice process is told apart from a preview that cannot open', () => {
  assert.equal(previewBusy(new Error('native voice: a call is open')), true)
  assert.equal(previewBusy(new Error('native voice: a call is already open')), true)
  assert.equal(previewBusy(new Error('native voice: a preview is already open')), true)
  assert.equal(
    previewBusy(
      new Error(
        "native voice did not open (Error invoking remote method 'nativevoice:start': Error: a voice process is already open for this window)"
      )
    ),
    true
  )
  assert.equal(
    previewBusy(new Error('native voice did not open (this sidecar has no voice)')),
    false
  )
  // A call starting closes a preview that is still opening.
  assert.equal(previewBusy(new Error('native voice did not open (it was closed)')), true)
  assert.equal(previewBusy(new Error('native voice did not open (native voice was closed)')), true)
  assert.equal(previewBusy(new Error('native voice did not open (engine-exited)')), false)
  assert.equal(previewBusy(null), false)
})

test('the default entry names the OS default device, and every device follows', () => {
  const menu = deviceMenu([YETI, { ...BUILT_IN, default: true }], 'default')
  assert.deepEqual(menu.options, [
    { value: 'default', label: `Default Device (${BUILT_IN.name})` },
    { value: YETI.id, label: YETI.name },
    { value: BUILT_IN.id, label: BUILT_IN.name }
  ])
  assert.equal(menu.unavailable, false)
})

test('a list without a default, or an empty one, has a plain default entry', () => {
  assert.deepEqual(deviceMenu([YETI], 'default').options[0], {
    value: 'default',
    label: 'Default Device'
  })
  assert.deepEqual(deviceMenu([], 'default'), {
    options: [{ value: 'default', label: 'Default Device' }],
    unavailable: false
  })
})

test('a stored device the list does not have is shown, marked unavailable', () => {
  const menu = deviceMenu([{ ...BUILT_IN, default: true }], YETI.id, YETI.name)
  assert.equal(menu.unavailable, true)
  assert.deepEqual(menu.options[1], { value: YETI.id, label: `${YETI.name} (unavailable)` })
  assert.equal(menu.options.length, 3)
})

test('an unavailable device stored without a name still has an entry', () => {
  const menu = deviceMenu([], YETI.id)
  assert.deepEqual(menu.options[1], { value: YETI.id, label: 'Saved device (unavailable)' })
})

test('before the lists come, a stored device shows as stored and is not called unavailable', () => {
  const menu = deviceMenu(null, YETI.id, YETI.name)
  assert.equal(menu.unavailable, false)
  assert.deepEqual(menu.options, [
    { value: 'default', label: 'Default Device' },
    { value: YETI.id, label: YETI.name }
  ])
})

test('a device listed is not listed twice', () => {
  const menu = deviceMenu([YETI, BUILT_IN], YETI.id, YETI.name)
  assert.equal(menu.options.filter((option) => option.value === YETI.id).length, 1)
  assert.equal(menu.unavailable, false)
})

test('a device without a name is listed by its id; entries without an id are left out', () => {
  const menu = deviceMenu([{ id: 'node.x', name: ' ' }, { name: 'no id' }, null], 'default')
  assert.deepEqual(menu.options.slice(1), [{ value: 'node.x', label: 'node.x' }])
})

test('a chosen device keeps its name from the list, or the one stored with it', () => {
  assert.equal(deviceName([YETI], YETI.id), YETI.name)
  assert.equal(deviceName([], YETI.id, { id: YETI.id, name: 'Old name' }), 'Old name')
  assert.equal(deviceName([], YETI.id, { id: BUILT_IN.id, name: BUILT_IN.name }), undefined)
  assert.equal(deviceName([YETI], 'default'), undefined)
})

// ---- previews against the window's one voice process ----------------------------------------

function rigFor(t, options) {
  const rig = createVoiceRig(options)
  t.after(() => rig.cleanup())
  return rig
}

const outcome = (promise) =>
  promise.then(
    () => null,
    (err) => err
  )

test('a call taking the voice process makes a preview busy, not failed', async (t) => {
  const rig = rigFor(t)
  // A call starting while a preview is still opening closes that preview.
  const opening = outcome(rig.voice.openPreview(previewParams()))
  const call = await rig.voice.openCall(callParams())
  const closed = await opening
  assert.ok(closed)
  assert.equal(previewBusy(closed), true)
  // No preview opens while the call is open.
  const refused = await outcome(rig.voice.openPreview(previewParams()))
  assert.ok(refused)
  assert.equal(previewBusy(refused), true)
  await call.close()
  // Once it is closed, a preview opens again.
  const after = await rig.voice.openPreview(previewParams())
  assert.equal(after.kind, 'preview')
  await after.close()
})

test('a preview asked for while the last one is still starting is busy', async (t) => {
  const rig = rigFor(t)
  const first = rig.voice.openPreview(previewParams())
  const second = await outcome(rig.voice.openPreview(previewParams()))
  assert.ok(second)
  assert.equal(previewBusy(second), true)
  await (await first).close()
})

test('a sidecar without voice, or a preview it refuses, is a failed preview', async (t) => {
  const noVoice = rigFor(t, { fake: { hello: 'no-voice' } })
  const err = await outcome(noVoice.voice.openPreview(previewParams()))
  assert.ok(err)
  assert.equal(previewBusy(err), false)
  const fatal = rigFor(t, { fake: { open_voice_preview: 'fatal' } })
  const refused = await outcome(fatal.voice.openPreview(previewParams()))
  assert.ok(refused)
  assert.equal(previewBusy(refused), false)
})
