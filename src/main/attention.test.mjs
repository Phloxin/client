// The unread badge and the taskbar flash in main (attention.js), with a fake window.
//   node --test src/main/attention.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { createAttention } from './attention.js'

const PNG = 'data:image/png;base64,AAAA'

function setup({ platform = 'linux', focused = false, testMode = false } = {}) {
  const state = { focused, destroyed: false }
  const calls = { flash: [], overlay: [], badge: [], tray: [] }
  const win = {
    isDestroyed: () => state.destroyed,
    flashFrame: (on) => calls.flash.push(on),
    setOverlayIcon: (image, description) => calls.overlay.push([image, description])
  }
  const attention = createAttention({
    platform,
    getWindow: () => win,
    anyWindowFocused: () => state.focused,
    setBadgeCount: (count) => calls.badge.push(count),
    imageFrom: (dataUrl) => ({ from: dataUrl }),
    setTrayUnread: (count) => calls.tray.push(count),
    testMode
  })
  return { attention, calls, state }
}

test('Windows gets the picture on the taskbar and the count on the tray', () => {
  const { attention, calls } = setup({ platform: 'win32' })
  attention.setBadge(3, PNG)
  attention.setBadge(0, null)
  assert.deepEqual(calls.overlay, [
    [{ from: PNG }, '3 unread'],
    [null, '']
  ])
  assert.deepEqual(calls.tray, [3, 0])
  assert.deepEqual(calls.badge, [])
})

test('the other platforms get the number', () => {
  const { attention, calls } = setup()
  attention.setBadge(3, null)
  attention.setBadge(0, null)
  assert.deepEqual(calls.badge, [3, 0])
  assert.deepEqual(calls.overlay, [])
  assert.deepEqual(calls.tray, [])
})

test('a bad count is ignored, and a bad picture is never loaded', () => {
  const { attention, calls } = setup({ platform: 'win32' })
  for (const bad of [-1, 1.5, '3', null, NaN]) attention.setBadge(bad, PNG)
  assert.deepEqual(calls.overlay, [])
  for (const bad of ['file:///etc/passwd', 7, null, PNG + 'A'.repeat(30_000)]) {
    attention.setBadge(2, bad)
  }
  assert.ok(calls.overlay.every(([image]) => image === null))
})

test('it flashes only while no Pylon window has the focus', () => {
  const { attention, calls, state } = setup({ focused: true })
  attention.flash('dm:1')
  assert.deepEqual(calls.flash, [])
  state.focused = false
  attention.flash('dm:1')
  assert.deepEqual(calls.flash, [true])
})

test('the flash ends with the last thing it was for', () => {
  const { attention, calls } = setup()
  attention.flash('call:1')
  attention.flash('dm:2')
  attention.settle('call:1')
  attention.settle('mention:9')
  assert.deepEqual(calls.flash, [true, true])
  attention.settle('dm:2')
  attention.settle('dm:2')
  assert.deepEqual(calls.flash, [true, true, false])
})

test('gaining the focus ends the flash, once', () => {
  const { attention, calls } = setup()
  attention.settleAll()
  assert.deepEqual(calls.flash, [])
  attention.flash('dm:1')
  attention.settleAll()
  attention.settleAll()
  attention.settle('dm:1')
  assert.deepEqual(calls.flash, [true, false])
})

test('a destroyed window is left alone', () => {
  const { attention, calls, state } = setup({ platform: 'win32' })
  state.destroyed = true
  attention.flash('dm:1')
  attention.setBadge(1, PNG)
  attention.settleAll()
  assert.deepEqual(calls.flash, [])
  assert.deepEqual(calls.overlay, [])
})

test('test mode notes the state and leaves the desktop alone', () => {
  const { attention, calls } = setup({ focused: true, testMode: true })
  attention.setBadge(2, null)
  attention.flash('dm:1')
  assert.deepEqual(attention.testState(), { count: 2, flashing: [] })
  attention.setAssumeUnfocused(true)
  attention.flash('dm:1')
  assert.deepEqual(attention.testState(), { count: 2, flashing: ['dm:1'] })
  attention.settle('dm:1')
  assert.deepEqual(attention.testState(), { count: 2, flashing: [] })
  assert.deepEqual(calls, { flash: [], overlay: [], badge: [], tray: [] })
})
