// What native receivers are told when the keys held change.
//   node --test src/renderer/src/lib/e2ee/receiveKeys.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { receiveKeyChanges } from './receiveKeys.js'

const key = (sender, epoch, fill = Number(sender) + epoch) => ({
  sender: String(sender),
  format: 1,
  epoch,
  key: new Uint8Array(16).fill(fill & 0xff)
})

// The changes as [type, sender, epoch], the key of an add checked to be the one given.
function shape(changes, keys) {
  return changes.map((change) => {
    if (change.type !== 'add') return [change.type, change.sender, change.epoch]
    assert.ok(keys.includes(change.key))
    return ['add', change.key.sender, change.key.epoch]
  })
}

test('the first set is all adds, in the order exported', () => {
  const keys = [key(100, 5), key(101, 5), key(100, 6)]
  const { told, changes } = receiveKeyChanges(new Map(), keys)
  assert.deepEqual(shape(changes, keys), [
    ['add', '100', 5],
    ['add', '101', 5],
    ['add', '100', 6]
  ])
  assert.equal(told.size, 3)
})

test('nothing changed, nothing told', () => {
  const keys = [key(100, 5), key(101, 5)]
  const { told } = receiveKeyChanges(new Map(), keys)
  const again = receiveKeyChanges(told, [key(100, 5), key(101, 5)])
  assert.deepEqual(again.changes, [])
})

test('an epoch entered is added and one retired is removed, removals first', () => {
  const { told } = receiveKeyChanges(new Map(), [key(100, 5), key(101, 5), key(100, 6)])
  const keys = [key(100, 6), key(101, 6), key(102, 6), key(100, 7)]
  const { changes } = receiveKeyChanges(told, keys)
  assert.deepEqual(shape(changes, keys), [
    ['remove', '100', 5],
    ['remove', '101', 5],
    ['add', '101', 6],
    ['add', '102', 6],
    ['add', '100', 7]
  ])
})

test('nothing told before is held any more: remove-all, then the new set', () => {
  const { told } = receiveKeyChanges(new Map(), [key(100, 1), key(101, 1), key(100, 2)])
  // Another group: the same senders and epoch bytes, other keys.
  const keys = [key(100, 1, 0xee), key(101, 1, 0xef)]
  const { changes } = receiveKeyChanges(told, keys)
  assert.deepEqual(shape(changes, keys), [
    ['remove-all', undefined, undefined],
    ['add', '100', 1],
    ['add', '101', 1]
  ])
})

test('every key gone is one remove-all, and after it nothing more is told', () => {
  const { told } = receiveKeyChanges(new Map(), [key(100, 1), key(101, 1)])
  const gone = receiveKeyChanges(told, [])
  assert.deepEqual(gone.changes, [{ type: 'remove-all' }])
  assert.equal(gone.told.size, 0)
  assert.deepEqual(receiveKeyChanges(gone.told, []).changes, [])
})

test('a key that changes in place while others stay is added again, which replaces it', () => {
  const { told } = receiveKeyChanges(new Map(), [key(100, 1), key(101, 1)])
  const keys = [key(100, 1), key(101, 1, 0x42)]
  const { changes } = receiveKeyChanges(told, keys)
  assert.deepEqual(shape(changes, keys), [['add', '101', 1]])
})

test('a change of format counts, and what is told keeps no key bytes', () => {
  const first = [key(100, 1)]
  const { told } = receiveKeyChanges(new Map(), first)
  const other = { ...key(100, 1), format: 2 }
  assert.equal(receiveKeyChanges(told, [other]).changes.length, 2)
  const bytes = Buffer.from(first[0].key)
  for (const entry of told.values()) {
    assert.deepEqual(Object.keys(entry).sort(), ['epoch', 'hash', 'sender'])
    assert.ok(!entry.hash.includes(bytes.toString('hex')))
    assert.ok(!entry.hash.includes(bytes.toString('base64')))
  }
})
