// The others' voices while the native voice process plays them (nativePlayout.js): the stored
// per-person and output settings as the process takes them, only changes written, who is
// talking, and the Chromium output Chromium's own sounds follow.
//   node --test src/renderer/src/lib/soup/nativePlayout.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  chromiumOutputForLabel,
  createNativePlayout,
  matchChromiumOutput,
  nativeGain,
  nativeOutputState,
  nativeStreamState
} from './nativePlayout.js'

const A = '1204998712233918464'
const B = '77'

const quietLog = () => ({ warn: () => {}, log: () => {} })

// A call's side of the playout: its sinks and what was written to it.
function fakeTarget(sinks = []) {
  const target = {
    list: sinks.map((clientId) => ({ clientId })),
    writes: [],
    sinks: () => target.list,
    setStream: async (params) => {
      target.writes.push({ set_stream: params })
      return true
    },
    setOutput: async (params) => {
      target.writes.push({ set_output: params })
      return true
    }
  }
  return target
}

const overrides = (map) => (clientId) => nativeStreamState(map[clientId])

test("a person's stored volume and mute map one to one onto the process's range", () => {
  assert.deepEqual(nativeStreamState(undefined), { gain: 1, muted: false })
  assert.deepEqual(nativeStreamState({ volume: 0.35, muted: false }), { gain: 0.35, muted: false })
  assert.deepEqual(nativeStreamState({ volume: 2, muted: true }), { gain: 2, muted: true })
  // The store does not clamp; the process refuses a gain out of 0 to 2.
  assert.deepEqual(nativeStreamState({ volume: 3.5 }), { gain: 2, muted: false })
  assert.deepEqual(nativeStreamState({ volume: -1 }), { gain: 0, muted: false })
  assert.deepEqual(nativeStreamState({ volume: 'loud' }), { gain: 1, muted: false })
  assert.equal(nativeGain(null), 1)
  assert.equal(nativeGain(Number.NaN, 0.5), 0.5)
  assert.deepEqual(nativeOutputState({ volume: 0.4, deafened: true }), {
    volume: 0.4,
    deafened: true
  })
  assert.deepEqual(nativeOutputState({}), { volume: 1, deafened: false })
})

test('attaching writes the output and every person once; later syncs write only changes', () => {
  const playout = createNativePlayout({ log: quietLog() })
  const target = fakeTarget([A, B, A])
  const stored = { [A]: { volume: 0.5, muted: false } }
  playout.attach(target)
  playout.sync({ volume: 0.8, deafened: false, stateOf: overrides(stored) })
  assert.deepEqual(target.writes, [
    { set_output: { volume: 0.8, deafened: false } },
    { set_stream: { client: A, gain: 0.5, muted: false } },
    { set_stream: { client: B, gain: 1, muted: false } }
  ])

  target.writes.length = 0
  playout.sync({ volume: 0.8, deafened: false, stateOf: overrides(stored) })
  assert.deepEqual(target.writes, [], 'nothing changed, nothing written')

  stored[B] = { volume: 0, muted: true }
  playout.sync({ volume: 0.8, deafened: true, stateOf: overrides(stored) })
  assert.deepEqual(target.writes, [
    { set_output: { volume: 0.8, deafened: true } },
    { set_stream: { client: B, gain: 0, muted: true } }
  ])
})

test("a person whose sinks went is forgotten, and their next sink's state is written again", () => {
  const playout = createNativePlayout({ log: quietLog() })
  const target = fakeTarget([A])
  playout.attach(target)
  playout.sync({ volume: 1, deafened: false, stateOf: overrides({}) })
  target.list = []
  playout.sync({ volume: 1, deafened: false, stateOf: overrides({}) })
  target.list = [{ clientId: A }]
  target.writes.length = 0
  playout.sync({ volume: 1, deafened: false, stateOf: overrides({}) })
  assert.deepEqual(target.writes, [{ set_stream: { client: A, gain: 1, muted: false } }])
})

test('detached, nothing is written and nobody talks; another call gets everything again', () => {
  const playout = createNativePlayout({ log: quietLog() })
  const first = fakeTarget([A])
  const stored = { [A]: { volume: 1.5, muted: false } }
  playout.attach(first)
  playout.sync({ volume: 0.6, deafened: true, stateOf: overrides(stored) })
  assert.equal(playout.setTalking(A, true), true)
  playout.detach()
  assert.equal(playout.attached, false)
  first.writes.length = 0
  playout.sync({ volume: 0.2, deafened: false, stateOf: overrides(stored) })
  assert.deepEqual(first.writes, [])
  assert.deepEqual(playout.talkers(true), [])
  assert.equal(playout.setTalking(A, true), false, 'no talking without a call')

  const second = fakeTarget([A])
  playout.attach(second)
  playout.sync({ volume: 0.6, deafened: true, stateOf: overrides(stored) })
  assert.deepEqual(second.writes, [
    { set_output: { volume: 0.6, deafened: true } },
    { set_stream: { client: A, gain: 1.5, muted: false } }
  ])
  assert.deepEqual(playout.talkers(true), [{ clientId: A, talking: false }])
})

test('talkers: one per remote microphone, talking only while detection is wanted', () => {
  const playout = createNativePlayout({ log: quietLog() })
  const target = fakeTarget([A, B])
  playout.attach(target)
  assert.deepEqual(playout.talkers(true), [
    { clientId: A, talking: false },
    { clientId: B, talking: false }
  ])
  assert.equal(playout.setTalking(A, true), true)
  assert.equal(playout.setTalking(A, true), false, 'the same value changes nothing')
  assert.deepEqual(playout.talkers(true), [
    { clientId: A, talking: true },
    { clientId: B, talking: false }
  ])
  // Stream attenuation for others off: nobody counts as talking, as with Chromium's detectors
  // stopped.
  assert.deepEqual(playout.talkers(false), [
    { clientId: A, talking: false },
    { clientId: B, talking: false }
  ])
  assert.deepEqual(playout.talkingClients(), [A])
  assert.equal(playout.setTalking(A, false), true)
  assert.deepEqual(playout.talkingClients(), [])
})

test('a write that is refused is logged and does not stop the others', async () => {
  const lines = []
  const playout = createNativePlayout({ log: { warn: (...p) => lines.push(p.join(' ')) } })
  const target = fakeTarget([A, B])
  target.setOutput = () => Promise.reject(new Error('set_output: volume is out of range'))
  playout.attach(target)
  playout.sync({ volume: 1, deafened: false, stateOf: overrides({}) })
  await new Promise((resolve) => setTimeout(resolve, 0))
  assert.equal(target.writes.length, 2)
  assert.ok(lines.some((line) => line.includes('set_output')))
})

const OUTPUTS = [
  { kind: 'audiooutput', deviceId: 'default', label: 'Default - Speakers (Realtek(R) Audio)' },
  { kind: 'audiooutput', deviceId: 'communications', label: 'Communications - Headset' },
  { kind: 'audiooutput', deviceId: 'hash-speakers', label: 'Speakers (Realtek(R) Audio)' },
  { kind: 'audiooutput', deviceId: 'hash-headset', label: 'Headset Earphone (USB Audio)' },
  { kind: 'audioinput', deviceId: 'hash-mic', label: 'Yeti Stereo Microphone' }
]

test("Chromium's sounds follow the native output to the Chromium output of the same name", () => {
  assert.equal(chromiumOutputForLabel(OUTPUTS, 'Speakers (Realtek(R) Audio)'), 'hash-speakers')
  assert.equal(chromiumOutputForLabel(OUTPUTS, 'headset earphone (usb audio) '), 'hash-headset')
  // No output of that name: Chromium's default output.
  assert.equal(chromiumOutputForLabel(OUTPUTS, 'Yeti Stereo Microphone'), 'default')
  assert.equal(chromiumOutputForLabel(OUTPUTS, 'Something Else'), 'default')
  // The pseudo-devices name another device by their label: never taken.
  assert.equal(chromiumOutputForLabel(OUTPUTS, 'Communications - Headset'), 'default')
  // The native choice is the OS default: Chromium's default.
  assert.equal(chromiumOutputForLabel(OUTPUTS, null), 'default')
  assert.equal(chromiumOutputForLabel(OUTPUTS, ''), 'default')
  assert.equal(chromiumOutputForLabel(null, 'Speakers (Realtek(R) Audio)'), 'default')
})

test('a name that differs is matched by containment either way, and says how it matched', () => {
  const outputs = [
    { kind: 'audiooutput', deviceId: 'default', label: 'Default' },
    { kind: 'audiooutput', deviceId: 'hash-hdmi', label: 'HDMI / DisplayPort 2 Output' },
    { kind: 'audiooutput', deviceId: 'hash-analog', label: 'Built-in Audio Analog Stereo' },
    {
      kind: 'audiooutput',
      deviceId: 'hash-analog-long',
      label: 'Built-in Audio Analog Stereo (Headphones)'
    },
    { kind: 'audiooutput', deviceId: 'hash-usb', label: 'USB Audio' }
  ]
  assert.deepEqual(matchChromiumOutput(outputs, 'HDMI / DisplayPort 2 Output'), {
    deviceId: 'hash-hdmi',
    match: 'exact',
    chromiumLabel: 'HDMI / DisplayPort 2 Output'
  })
  assert.equal(matchChromiumOutput(outputs, 'hdmi / displayport 2 output').match, 'loose')
  // Chromium's label holds the OS name: the shortest such label.
  assert.deepEqual(matchChromiumOutput(outputs, 'Analog Stereo'), {
    deviceId: 'hash-analog',
    match: 'contains',
    chromiumLabel: 'Built-in Audio Analog Stereo'
  })
  // The OS name holds Chromium's label: the longest such label.
  assert.deepEqual(matchChromiumOutput(outputs, 'Jabra USB Audio Device'), {
    deviceId: 'hash-usb',
    match: 'contained',
    chromiumLabel: 'USB Audio'
  })
  // Nothing alike, or no name: Chromium's default, and why.
  assert.deepEqual(matchChromiumOutput(outputs, 'Bluetooth Earbuds'), {
    deviceId: 'default',
    match: 'none',
    chromiumLabel: null
  })
  assert.equal(matchChromiumOutput(outputs, null).match, 'os-default')
  // A pseudo-device's label is never taken, however it reads.
  assert.equal(matchChromiumOutput(outputs, 'Default').deviceId, 'default')
  assert.equal(matchChromiumOutput(outputs, 'Default').match, 'none')
})
