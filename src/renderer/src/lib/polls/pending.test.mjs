import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createPendingPollStore } from './pending.js'

const SCOPE_A = JSON.stringify(['pylon.example', '1'])
const SCOPE_B = JSON.stringify(['other.example', '1'])

const poll = (question) => ({ question, options: [], durationMs: 3_600_000 })

// A store in scope A that counts how often it told its listeners.
function setup() {
  const store = createPendingPollStore()
  store.setScope(SCOPE_A)
  const seen = { changes: 0 }
  store.subscribe(() => seen.changes++)
  return { store, seen }
}

test('a poll set for a channel reads back as the same object, and only there', () => {
  const { store } = setup()
  const lunch = poll('Lunch?')
  store.set('10', lunch)
  assert.equal(store.get('10'), lunch)
  assert.equal(store.get('11'), null)
  assert.equal(store.get(null), null)
})

test('channel ids as numbers and strings are the same channel', () => {
  const { store } = setup()
  const lunch = poll('Lunch?')
  store.set(10, lunch)
  assert.equal(store.get('10'), lunch)
  store.clear('10')
  assert.equal(store.get(10), null)
})

test('clearing or setting null removes the poll', () => {
  const { store } = setup()
  store.set('10', poll('Lunch?'))
  store.clear('10')
  assert.equal(store.get('10'), null)
  store.set('10', poll('Dinner?'))
  store.set('10', null)
  assert.equal(store.get('10'), null)
})

test('another scope does not see the polls, and coming back shows them again', () => {
  const { store } = setup()
  const lunch = poll('Lunch?')
  store.set('10', lunch)
  store.setScope(SCOPE_B)
  assert.equal(store.get('10'), null)
  store.setScope(null)
  assert.equal(store.get('10'), null)
  store.setScope(SCOPE_A)
  assert.equal(store.get('10'), lunch)
})

test('with no scope a poll is kept only until a scope is set', () => {
  const store = createPendingPollStore()
  store.set('10', poll('Lunch?'))
  assert.ok(store.get('10'))
  store.setScope(SCOPE_A)
  store.setScope(null)
  assert.equal(store.get('10'), null)
})

test('a sent poll is forgotten wherever it waits, even after a scope switch', () => {
  const { store } = setup()
  const lunch = poll('Lunch?')
  store.set('10', lunch)
  store.setScope(SCOPE_B)
  store.forget(lunch)
  store.setScope(SCOPE_A)
  assert.equal(store.get('10'), null)
})

test('a poll saved in place of the one sent stays when the send finishes', () => {
  const { store } = setup()
  const sent = poll('Lunch?')
  const next = poll('Dinner?')
  store.set('10', sent)
  store.set('10', next)
  store.forget(sent)
  assert.equal(store.get('10'), next)
})

test('a poll is marked as sending by identity until the send ends', () => {
  const { store } = setup()
  const lunch = poll('Lunch?')
  store.set('10', lunch)
  assert.equal(store.isSending(lunch), false)
  store.setSending(lunch, true)
  assert.equal(store.isSending(lunch), true)
  assert.equal(store.isSending(poll('Lunch?')), false)
  assert.equal(store.isSending(null), false)
  store.setSending(lunch, false)
  assert.equal(store.isSending(lunch), false)
})

test('listeners hear every change and nothing else, until they unsubscribe', () => {
  const { store, seen } = setup()
  const lunch = poll('Lunch?')
  store.set('10', lunch)
  assert.equal(seen.changes, 1)
  store.setSending(lunch, true)
  store.setSending(lunch, true)
  assert.equal(seen.changes, 2)
  store.setSending(lunch, false)
  store.forget(lunch)
  assert.equal(seen.changes, 4)
  // Nothing held: no change to tell.
  store.clear('10')
  store.forget(lunch)
  store.setScope(SCOPE_A)
  assert.equal(seen.changes, 4)
  store.setScope(SCOPE_B)
  assert.equal(seen.changes, 5)

  let late = 0
  const stop = store.subscribe(() => late++)
  store.set('11', poll('Tea?'))
  stop()
  store.clear('11')
  assert.equal(late, 1)
})
