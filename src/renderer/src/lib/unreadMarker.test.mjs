import assert from 'node:assert/strict'
import test from 'node:test'

import { nextMarkers, withoutMarker } from './unreadMarker.js'

// One pass for chat 'a' (plus whatever `extra` overrides): on screen and
// focused unless said otherwise, read up to '100', newest message '105'.
function pass(markers, extra = {}) {
  const {
    visible = ['a'],
    focused = true,
    wasReading = [],
    readStates = { a: '100' },
    lastMessageIds = { a: '105' }
  } = extra
  return nextMarkers(markers, {
    visible: new Set(visible),
    reading: new Set(focused ? visible : []),
    wasReading: new Set(wasReading),
    readStates,
    lastMessageIds
  })
}

test('opening an unread chat marks where the unread part starts: the old cursor', () => {
  assert.deepEqual(pass({}), { a: { afterId: '100' } })
})

test('opening a chat with nothing unread leaves it without a marker', () => {
  assert.deepEqual(pass({}, { readStates: { a: '105' } }), {})
  // One left over from an earlier visit goes as well.
  assert.deepEqual(pass({ a: { afterId: '90' } }, { readStates: { a: '105' } }), {})
})

test('staying in the chat while messages arrive and are acked keeps the marker', () => {
  const opened = pass({})
  // The ack moved the cursor to 105, then 106 and 107 arrived and were acked.
  const later = pass(opened, {
    wasReading: ['a'],
    readStates: { a: '107' },
    lastMessageIds: { a: '107' }
  })
  assert.equal(later, opened)
  // An ack from another session moves the cursor past the marker: still kept.
  const acked = pass(opened, { wasReading: ['a'], readStates: { a: '120' } })
  assert.equal(acked, opened)
})

test('losing window focus keeps the marker', () => {
  const opened = pass({})
  const blurred = pass(opened, { focused: false, wasReading: ['a'], readStates: { a: '105' } })
  assert.equal(blurred, opened)
})

test('regaining focus with new unread messages moves the marker to the current cursor', () => {
  const opened = pass({})
  // Read up to 105 before the window lost focus; 106..109 came in meanwhile.
  const back = pass(opened, {
    wasReading: [],
    readStates: { a: '105' },
    lastMessageIds: { a: '109' }
  })
  assert.deepEqual(back, { a: { afterId: '105' } })
})

test('regaining focus with nothing unread removes the marker', () => {
  const opened = pass({})
  const back = pass(opened, { readStates: { a: '105' }, lastMessageIds: { a: '105' } })
  assert.deepEqual(back, {})
})

test('a chat that leaves the screen loses its marker, focused or not', () => {
  const opened = pass({})
  assert.deepEqual(pass(opened, { visible: [], wasReading: ['a'] }), {})
  assert.deepEqual(pass(opened, { visible: [], focused: false }), {})
})

test('other chats keep their markers', () => {
  const markers = { b: { afterId: '7' } }
  const next = pass(markers, { visible: ['a', 'b'], wasReading: ['b'] })
  assert.deepEqual(next, { a: { afterId: '100' }, b: { afterId: '7' } })
})

test('a channel never read gets no marker', () => {
  assert.deepEqual(pass({}, { readStates: { a: null } }), {})
  assert.deepEqual(pass({}, { readStates: {} }), {})
})

test('an empty channel is not unread', () => {
  assert.deepEqual(pass({}, { lastMessageIds: { a: null } }), {})
})

test('a chat on screen while the window has no focus gets no marker yet', () => {
  assert.deepEqual(pass({}, { focused: false }), {})
})

test('the markers passed in are never changed', () => {
  const markers = Object.freeze({ a: Object.freeze({ afterId: '90' }), z: { afterId: '1' } })
  const next = pass(markers, { visible: ['a'] })
  assert.deepEqual(next, { a: { afterId: '100' } })
  assert.deepEqual(markers, { a: { afterId: '90' }, z: { afterId: '1' } })
})

test('nothing to change returns the same object', () => {
  const markers = { a: { afterId: '100' } }
  assert.equal(pass(markers, { wasReading: ['a'] }), markers)
  assert.equal(pass(markers), markers)
})

test('withoutMarker drops one chat and leaves an absent one alone', () => {
  const markers = { a: { afterId: '1' }, b: { afterId: '2' } }
  assert.deepEqual(withoutMarker(markers, 'a'), { b: { afterId: '2' } })
  assert.deepEqual(markers, { a: { afterId: '1' }, b: { afterId: '2' } })
  assert.equal(withoutMarker(markers, 'c'), markers)
})
