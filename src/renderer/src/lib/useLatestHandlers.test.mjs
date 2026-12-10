import assert from 'node:assert/strict'
import test from 'node:test'

import { createLatestHandlers } from './useLatestHandlers.js'

test('a wrapper keeps its identity and calls the handler set last', () => {
  const calls = []
  const { wrappers, update } = createLatestHandlers({ send: (x) => calls.push(['first', x]) })
  const send = wrappers.send
  send(1)
  update({ send: (x) => calls.push(['second', x]) })
  assert.equal(wrappers.send, send)
  send(2)
  assert.deepEqual(calls, [
    ['first', 1],
    ['second', 2]
  ])
})

test('a wrapper passes every argument and returns the result', async () => {
  const { wrappers } = createLatestHandlers({
    add: (a, b, c) => a + b + c,
    later: async (v) => `got ${v}`
  })
  assert.equal(wrappers.add(1, 2, 3), 6)
  assert.equal(await wrappers.later('x'), 'got x')
})

test('a handler that is missing in the current set is skipped', () => {
  const { wrappers, update } = createLatestHandlers({ react: () => 'reacted' })
  update({ react: undefined })
  assert.equal(wrappers.react('id'), undefined)
  update({})
  assert.equal(wrappers.react('id'), undefined)
})

test('the names come from the first set', () => {
  const { wrappers, update } = createLatestHandlers({ a: () => 'a' })
  update({ a: () => 'a2', b: () => 'b' })
  assert.deepEqual(Object.keys(wrappers), ['a'])
  assert.equal(wrappers.a(), 'a2')
})

test('each set of wrappers reads only its own handlers', () => {
  const one = createLatestHandlers({ get: () => 1 })
  const two = createLatestHandlers({ get: () => 2 })
  one.update({ get: () => 3 })
  assert.equal(one.wrappers.get(), 3)
  assert.equal(two.wrappers.get(), 2)
})
