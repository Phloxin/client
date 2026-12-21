// The native media switch: its carry-over from the two older switches, and how it reaches
// voice and shares together with their environment overrides (nativeMediaSetting.js).
//   node --test src/main/nativeMediaSetting.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'
import { posix } from 'node:path'

import { carryOverNativeMedia, nativeMediaOn } from './nativeMediaSetting.js'
import { nativeVoiceEnabled } from './nativeVoiceSetting.js'
import { nativeShareSource } from './nativeShareSource.js'

const OTHER = { hardwareAcceleration: false, nativeShareMaxBitrateMbps: 20 }

test('carry-over: native voice on writes the switch true, whatever the share was', () => {
  for (const nativeScreenShare of [true, false, undefined]) {
    const stored = { ...OTHER, nativeVoice: true, nativeScreenShare }
    assert.deepEqual(carryOverNativeMedia(stored), { ...stored, nativeMedia: true })
  }
})

test('carry-over: native voice off or absent writes the switch false, whatever the share was', () => {
  for (const nativeVoice of [false, undefined]) {
    for (const nativeScreenShare of [true, false]) {
      const stored = { ...OTHER, nativeVoice, nativeScreenShare }
      const carried = carryOverNativeMedia(stored)
      assert.deepEqual(carried, { ...stored, nativeMedia: false })
      assert.equal(nativeMediaOn(carried), false)
    }
  }
})

test('carry-over: native screen share alone writes false and is left in place', () => {
  const carried = carryOverNativeMedia({ nativeScreenShare: true })
  assert.deepEqual(carried, { nativeScreenShare: true, nativeMedia: false })
  assert.equal(nativeMediaOn(carried), false)
})

test('carry-over: the older keys stay as stored, so an older build still reads them', () => {
  const carried = carryOverNativeMedia({ nativeVoice: true, nativeScreenShare: true })
  assert.equal(carried.nativeVoice, true)
  assert.equal(carried.nativeScreenShare, true)
})

test('carry-over: a switch already stored wins, either value, and nothing is written', () => {
  assert.equal(carryOverNativeMedia({ nativeMedia: false, nativeVoice: true }), null)
  assert.equal(carryOverNativeMedia({ nativeMedia: true, nativeVoice: false }), null)
})

test('carry-over: a second run changes nothing', () => {
  const once = carryOverNativeMedia({ ...OTHER, nativeVoice: true, nativeScreenShare: false })
  assert.equal(carryOverNativeMedia(once), null)
})

test('carry-over after the user switched off: stays off, though nativeVoice is still true', () => {
  const stored = { nativeVoice: true, nativeMedia: false }
  assert.equal(carryOverNativeMedia(stored), null)
  assert.equal(nativeMediaOn(stored), false)
})

test('carry-over: nothing to do when neither older key is stored', () => {
  assert.equal(carryOverNativeMedia({}), null)
  assert.equal(carryOverNativeMedia(OTHER), null)
})

test('carry-over: does not change the object it is given, and ignores non-objects', () => {
  const stored = { nativeVoice: true, nativeScreenShare: true }
  carryOverNativeMedia(stored)
  assert.deepEqual(stored, { nativeVoice: true, nativeScreenShare: true })
  for (const value of [null, undefined, 'x', 3, []]) {
    assert.equal(carryOverNativeMedia(value), null)
  }
})

test('the switch is on only for a stored true', () => {
  assert.equal(nativeMediaOn({ nativeMedia: true }), true)
  for (const settings of [
    {},
    { nativeMedia: false },
    { nativeMedia: 'true' },
    { nativeMedia: 1 }
  ]) {
    assert.equal(nativeMediaOn(settings), false)
  }
  assert.equal(nativeMediaOn(undefined), false)
  assert.equal(nativeMediaOn(null), false)
})

test('the old keys no longer switch anything on', () => {
  assert.equal(nativeMediaOn({ nativeVoice: true, nativeScreenShare: true }), false)
})

const WAYLAND = { platform: 'linux', sessionType: 'wayland', isAbsolute: posix.isAbsolute }
const X11 = { platform: 'linux', sessionType: 'x11', isAbsolute: posix.isAbsolute }

test('switch on: voice is on and a share uses the screen where it can', () => {
  const setting = nativeMediaOn({ nativeMedia: true })
  assert.equal(nativeVoiceEnabled({ env: undefined, setting }), true)
  assert.deepEqual(nativeShareSource({ ...WAYLAND, env: undefined, setting }), { screen: true })
  assert.equal(nativeShareSource({ ...X11, env: undefined, setting }), null)
})

test('switch off: voice is off and a share is not native', () => {
  const setting = nativeMediaOn({})
  assert.equal(nativeVoiceEnabled({ env: undefined, setting }), false)
  assert.equal(nativeShareSource({ ...WAYLAND, env: undefined, setting }), null)
})

test('each environment override still wins for its own part only', () => {
  const on = nativeMediaOn({ nativeMedia: true })
  const off = nativeMediaOn({})
  // Voice forced off while the switch is on: the share is unaffected.
  assert.equal(nativeVoiceEnabled({ env: 'off', setting: on }), false)
  assert.deepEqual(nativeShareSource({ ...WAYLAND, env: undefined, setting: on }), { screen: true })
  // Share forced off while the switch is on: voice is unaffected.
  assert.equal(nativeShareSource({ ...WAYLAND, env: 'off', setting: on }), null)
  assert.equal(nativeVoiceEnabled({ env: undefined, setting: on }), true)
  // Each forced on while the switch is off: the other part stays off.
  assert.equal(nativeVoiceEnabled({ env: 'on', setting: off }), true)
  assert.equal(nativeShareSource({ ...WAYLAND, env: undefined, setting: off }), null)
  assert.deepEqual(nativeShareSource({ ...WAYLAND, env: 'screen', setting: off }), { screen: true })
  assert.equal(nativeVoiceEnabled({ env: undefined, setting: off }), false)
})
