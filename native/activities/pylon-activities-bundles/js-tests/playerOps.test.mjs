import assert from 'node:assert/strict'
import test from 'node:test'

import { readPlayerOp } from '../shell/playerOps.js'

test('player ops are read as the player protocol gives them', () => {
  const read = (fields) => readPlayerOp({ type: 'player', ...fields })
  assert.deepEqual(
    read({ op: 'place', rect: { x: 0, y: 10.5, width: 640, height: 360, extra: 1 } }),
    {
      type: 'player',
      op: 'place',
      rect: { x: 0, y: 10.5, width: 640, height: 360 }
    }
  )
  assert.deepEqual(read({ op: 'place', rect: null }), { type: 'player', op: 'place', rect: null })
  assert.deepEqual(read({ op: 'load', videoId: 'M7lc1UVf-VE', startMs: 0, play: false }), {
    type: 'player',
    op: 'load',
    videoId: 'M7lc1UVf-VE',
    startMs: 0,
    play: false
  })
  assert.equal(
    read({ op: 'load', videoId: 'a_b-c_d-e_f', startMs: 86_400_000, play: true }).type,
    'player'
  )
  for (const op of ['play', 'pause', 'unload'])
    assert.deepEqual(read({ op }), { type: 'player', op })
  assert.deepEqual(read({ op: 'seek', positionMs: 1500 }), {
    type: 'player',
    op: 'seek',
    positionMs: 1500
  })
  assert.deepEqual(read({ op: 'volume', volume: 37.5, muted: true }), {
    type: 'player',
    op: 'volume',
    volume: 37.5,
    muted: true
  })
  assert.equal(read({ op: 'volume', volume: 0, muted: false }).type, 'player')
  assert.equal(read({ op: 'volume', volume: 100, muted: false }).type, 'player')
  for (const rate of [25, 50, 75, 100, 125, 150, 175, 200]) {
    assert.deepEqual(read({ op: 'rate', rate }), { type: 'player', op: 'rate', rate })
  }
  for (const on of [true, false]) {
    assert.deepEqual(read({ op: 'captions', on }), { type: 'player', op: 'captions', on })
  }
  assert.deepEqual(read({ op: 'describe', id: 4294967295, videoId: 'M7lc1UVf-VE' }), {
    type: 'player',
    op: 'describe',
    id: 4294967295,
    videoId: 'M7lc1UVf-VE'
  })
})

test('a malformed player op is dropped with a reason', () => {
  const rect = { x: 0, y: 0, width: 10, height: 10 }
  for (const bad of [
    {},
    { op: 'teleport' },
    { op: 'place' },
    { op: 'place', rect: { ...rect, x: -1 } },
    { op: 'place', rect: { ...rect, width: Infinity } },
    { op: 'place', rect: { ...rect, height: NaN } },
    { op: 'place', rect: { ...rect, y: '0' } },
    { op: 'place', rect: { x: 0, y: 0, width: 10 } },
    { op: 'load', videoId: 'M7lc1UVf-V', startMs: 0, play: true },
    { op: 'load', videoId: 'M7lc1UVf-VEx', startMs: 0, play: true },
    { op: 'load', videoId: 'M7lc1UVf+VE', startMs: 0, play: true },
    { op: 'load', videoId: 'M7lc1UVf-VE', startMs: -1, play: true },
    { op: 'load', videoId: 'M7lc1UVf-VE', startMs: 1.5, play: true },
    { op: 'load', videoId: 'M7lc1UVf-VE', startMs: 86_400_001, play: true },
    { op: 'load', videoId: 'M7lc1UVf-VE', startMs: 0, play: 'yes' },
    { op: 'load', videoId: 'M7lc1UVf-VE', startMs: 0 },
    { op: 'seek' },
    { op: 'seek', positionMs: -5 },
    { op: 'seek', positionMs: 86_400_001 },
    { op: 'volume', volume: 101, muted: false },
    { op: 'volume', volume: -1, muted: false },
    { op: 'volume', volume: 50 },
    { op: 'volume', volume: NaN, muted: false },
    { op: 'rate', rate: 110 },
    { op: 'rate', rate: '100' },
    { op: 'rate', rate: 1.5 },
    { op: 'captions' },
    { op: 'captions', on: 'true' },
    { op: 'captions', on: 1 },
    { op: 'describe', id: -1, videoId: 'M7lc1UVf-VE' },
    { op: 'describe', id: 1.5, videoId: 'M7lc1UVf-VE' },
    { op: 'describe', id: 2 ** 32, videoId: 'M7lc1UVf-VE' },
    { op: 'describe', id: 1, videoId: 'nope' }
  ]) {
    const read = readPlayerOp({ type: 'player', ...bad })
    assert.equal(read.type, 'drop', JSON.stringify(bad))
    assert.equal(typeof read.why, 'string')
  }
})
