import assert from 'node:assert/strict'
import test from 'node:test'

import { createSpeakingStore } from './speakingStore.js'

test('a client is not speaking until set, and reads back what was set', () => {
  const store = createSpeakingStore()
  assert.equal(store.get('1'), false)
  store.set('1', true)
  assert.equal(store.get('1'), true)
  assert.equal(store.get('2'), false)
  store.set('1', false)
  assert.equal(store.get('1'), false)
})

test('the snapshot is replaced on a change and left alone otherwise', () => {
  const store = createSpeakingStore()
  const empty = store.getSnapshot()
  store.set('1', false)
  assert.equal(store.getSnapshot(), empty, 'not speaking was already the case')
  store.set('1', true)
  const one = store.getSnapshot()
  assert.notEqual(one, empty)
  assert.deepEqual(one, { 1: true })
  store.set('1', true)
  assert.equal(store.getSnapshot(), one, 'speaking again changes nothing')
  store.set('2', true)
  assert.deepEqual(store.getSnapshot(), { 1: true, 2: true })
  assert.deepEqual(one, { 1: true }, 'an earlier snapshot is never written to')
})

test('a stopped speaker stays in the snapshot as false', () => {
  const store = createSpeakingStore()
  store.set('1', true)
  store.set('1', false)
  assert.deepEqual(store.getSnapshot(), { 1: false })
})

test('clear empties the map, and is a no-op on an empty one', () => {
  const store = createSpeakingStore()
  const empty = store.getSnapshot()
  store.clear()
  assert.equal(store.getSnapshot(), empty)
  store.set('1', true)
  store.set('2', true)
  store.clear()
  assert.deepEqual(store.getSnapshot(), {})
  assert.equal(store.get('1'), false)
  assert.equal(store.get('2'), false)
})

test('listeners hear each real change once, and nothing after unsubscribing', () => {
  const store = createSpeakingStore()
  const heard = []
  const unsubscribe = store.subscribe(() => heard.push(store.getSnapshot()))
  store.set('1', true)
  store.set('1', true)
  store.set('2', false)
  store.set('1', false)
  store.clear()
  store.clear()
  assert.deepEqual(heard, [{ 1: true }, { 1: false }, {}])
  unsubscribe()
  store.set('3', true)
  assert.equal(heard.length, 3)
})

test('a listener that unsubscribes another during a change does not stop the rest', () => {
  const store = createSpeakingStore()
  const calls = []
  let offB = null
  store.subscribe(() => {
    calls.push('a')
    offB?.()
  })
  offB = store.subscribe(() => calls.push('b'))
  store.subscribe(() => calls.push('c'))
  store.set('1', true)
  assert.deepEqual(calls, ['a', 'b', 'c'])
  store.set('1', false)
  assert.deepEqual(calls, ['a', 'b', 'c', 'a', 'c'])
})

test('two stores are independent', () => {
  const a = createSpeakingStore()
  const b = createSpeakingStore()
  a.set('1', true)
  assert.equal(b.get('1'), false)
  assert.deepEqual(b.getSnapshot(), {})
})
