// What goes through the object the web helper gives the page: whole buffers, and only the part of one that
// is the message.
import assert from 'node:assert/strict'
import test from 'node:test'

import { host } from '../shell/host.js'

test('bytes cross as a buffer of just the message', (t) => {
  const posted = []
  globalThis.window = { pylonHost: { post: (json, buffer) => posted.push([json, buffer]) } }
  t.after(() => delete globalThis.window)
  host.post('{}')
  const whole = new Uint8Array([1, 2, 3])
  host.post('{}', whole)
  host.post('{}', new Uint8Array([9, 1, 2, 9]).subarray(1, 3))
  assert.deepEqual(posted[0], ['{}', undefined])
  assert.equal(posted[1][1], whole.buffer)
  assert.deepEqual([...new Uint8Array(posted[2][1])], [1, 2])
  assert.equal(posted[2][1].byteLength, 2)
})

test('the listener gets bytes, or none', (t) => {
  const heard = []
  globalThis.window = { pylonHost: {} }
  t.after(() => delete globalThis.window)
  host.onMessage((json, bytes) => heard.push([json, bytes]))
  window.pylonHost.onMessage('a', new Uint8Array([4, 5]).buffer)
  window.pylonHost.onMessage('b', undefined)
  assert.ok(heard[0][1] instanceof Uint8Array)
  assert.deepEqual([...heard[0][1]], [4, 5])
  assert.deepEqual(heard[1], ['b', undefined])
})
