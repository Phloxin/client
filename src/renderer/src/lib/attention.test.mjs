// The unread badge's count and when it is sent to main (attention.js).
//   node --test src/renderer/src/lib/attention.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

const sent = []
globalThis.window = {
  api: { platform: 'linux', attention: { setBadge: (...args) => sent.push(args) } }
}
const { setBadgeEnabled, setWaitingCount, waitingCount } = await import('./attention.js')
const { badgeText } = await import('./badgeImage.js')

const dm = (id, last) => ({ id, type: 'dm', last_message_id: last })
const channel = (id, last) => ({ id, type: 'voice', last_message_id: last })

test('unread DMs count, each once; read and empty ones do not', () => {
  const channels = [dm('1', '50'), dm('2', '50'), dm('3', '50'), dm('4', null)]
  // '2' is read, '3' was never opened.
  assert.equal(waitingCount(channels, { 1: '40', 2: '50', 3: null }, {}), 2)
})

test('a server channel counts only for a mention we have not read', () => {
  const channels = [channel('1', '50')]
  assert.equal(waitingCount(channels, { 1: '40' }, {}), 0)
  assert.equal(waitingCount(channels, { 1: '40' }, { 1: '45' }), 1)
  assert.equal(waitingCount(channels, {}, { 1: '45' }), 1)
  // Read past the mention, with newer messages still unread.
  assert.equal(waitingCount(channels, { 1: '47' }, { 1: '45' }), 0)
  assert.equal(waitingCount(channels, { 1: '50' }, { 1: '45' }), 0)
  // The mention was deleted.
  assert.equal(waitingCount(channels, { 1: '40' }, { 1: null }), 0)
})

test('a mention in a DM does not count it twice', () => {
  assert.equal(waitingCount([dm('1', '50')], { 1: '40' }, { 1: '50' }), 1)
})

test('ids compare as numbers do, past what a Number holds', () => {
  const channels = [channel('1', '10000000000000000002')]
  const acked = { 1: '9999999999999999999' }
  assert.equal(waitingCount(channels, acked, { 1: '10000000000000000001' }), 1)
})

test('nothing is sent before a count is reported, then only changes are', () => {
  setBadgeEnabled(true)
  setBadgeEnabled(false)
  setBadgeEnabled(true)
  assert.deepEqual(sent, [])
  setWaitingCount(0)
  setWaitingCount(0)
  setWaitingCount(2)
  assert.deepEqual(sent, [
    [0, null],
    [2, null]
  ])
})

test('turning the badge off clears it, turning it on brings the count back', () => {
  sent.length = 0
  setBadgeEnabled(false)
  setWaitingCount(5)
  setBadgeEnabled(true)
  assert.deepEqual(sent, [
    [0, null],
    [5, null]
  ])
})

test('the picture has room for one digit', () => {
  assert.deepEqual([1, 9, 10, 120].map(badgeText), ['1', '9', '9+', '9+'])
})
