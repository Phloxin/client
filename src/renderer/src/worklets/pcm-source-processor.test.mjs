// The screen-share sound's worklet ring (pcm-source-processor.js): the prebuffer and the
// high-water trim that keeps a burst of frames from staying as delay.
//   node --test src/renderer/src/worklets/pcm-source-processor.test.mjs
//
// The worklet runs in an AudioWorkletGlobalScope; the few globals it reads are stood in for
// here, and registerProcessor hands the class over so it can be driven directly.
import assert from 'node:assert/strict'
import test from 'node:test'

const RATE = 48_000
let Processor = null
globalThis.sampleRate = RATE
globalThis.currentTime = 0
globalThis.AudioWorkletProcessor = class {
  constructor() {
    this.port = { posted: [], postMessage: (message) => this.port.posted.push(message) }
  }
}
globalThis.registerProcessor = (name, processor) => {
  if (name === 'pcm-source') Processor = processor
}

const { trimOldest } = await import('./pcm-source-processor.js')

const ms = (value) => Math.floor((RATE * value) / 1000)
const QUANTUM = 128

// A stereo chunk of `frames` frames whose samples count up from `from` (left) and are negated
// (right), so where each sample came from can be told after the ring.
function chunk(frames, from) {
  const interleaved = new Float32Array(frames * 2)
  for (let i = 0; i < frames; i++) {
    interleaved[i * 2] = from + i
    interleaved[i * 2 + 1] = -(from + i)
  }
  return interleaved
}

function render(processor) {
  const left = new Float32Array(QUANTUM)
  const right = new Float32Array(QUANTUM)
  processor.process([], [[left, right]])
  return { left, right }
}

test('trimOldest leaves the target and moves the read position past what it drops', () => {
  const ring = [new Float32Array(100), new Float32Array(100)]
  for (let i = 0; i < 100; i++) {
    ring[0][i] = i
    ring[1][i] = -i
  }
  // 60 buffered from 10: 30 are dropped, playback goes on from 40.
  assert.equal(trimOldest(ring, 10, 60, 30, 0), 40)
  assert.equal(ring[0][40], 40)
  // Across the end of the ring.
  assert.equal(trimOldest(ring, 90, 50, 20, 0), 20)
})

test('trimOldest does nothing at or under the target', () => {
  const ring = [Float32Array.from([1, 2, 3, 4]), Float32Array.from([5, 6, 7, 8])]
  assert.equal(trimOldest(ring, 1, 2, 2, 2), 1)
  assert.equal(trimOldest(ring, 1, 1, 2, 2), 1)
  assert.deepEqual([...ring[0]], [1, 2, 3, 4])
  assert.deepEqual([...ring[1]], [5, 6, 7, 8])
})

test('trimOldest fades from the audio that would have played into the audio kept', () => {
  const size = 64
  const ring = [new Float32Array(size), new Float32Array(size)]
  // Ones where playback would have gone on, zeros from where it goes on now; the cut wraps.
  const readPos = 50
  for (let i = 0; i < size; i++) {
    ring[0][(readPos + i) % size] = i < 20 ? 1 : 0
    ring[1][(readPos + i) % size] = i < 20 ? -1 : 0
  }
  const fade = 4
  const next = trimOldest(ring, readPos, 40, 20, fade)
  assert.equal(next, (readPos + 20) % size)
  const faded = Array.from({ length: fade }, (_, i) => ring[0][(next + i) % size])
  // From mostly the old audio to mostly the new, each step closer to the new.
  assert.deepEqual(
    faded.map((v) => Number(v.toFixed(3))),
    [0.8, 0.6, 0.4, 0.2]
  )
  assert.deepEqual(
    Array.from({ length: fade }, (_, i) => Number(ring[1][(next + i) % size].toFixed(3))),
    [-0.8, -0.6, -0.4, -0.2]
  )
  // Past the fade the audio kept is untouched.
  for (let i = fade; i < 20; i++) assert.equal(ring[0][(next + i) % size], 0)
})

test('trimOldest fades over no more frames than it keeps or drops', () => {
  const ring = [new Float32Array(16).fill(1), new Float32Array(16).fill(1)]
  for (let i = 8; i < 16; i++) ring[0][i] = 0
  // Two dropped, fade 8 asked: two frames are faded.
  const next = trimOldest(ring, 6, 10, 8, 8)
  assert.equal(next, 8)
  assert.deepEqual(
    [...ring[0].slice(8, 12)].map((v) => Number(v.toFixed(3))),
    [0.667, 0.333, 0, 0]
  )
})

test('playback starts once 25 ms is buffered', () => {
  const processor = new Processor()
  processor.push(chunk(ms(20), 1))
  assert.equal(render(processor).left[0], 0)
  assert.equal(processor.priming, true)
  processor.push(chunk(ms(10), 1 + ms(20)))
  const { left, right } = render(processor)
  assert.equal(left[0], 1)
  assert.equal(right[0], -1)
  assert.equal(processor.priming, false)
})

test('a burst over 55 ms is cut back to 25 ms of the newest audio, and counted', () => {
  const processor = new Processor()
  let next = 1
  // Six 10 ms frames at once, as a stalled capture delivers them.
  for (let i = 0; i < 5; i++) {
    processor.push(chunk(ms(10), next))
    next += ms(10)
  }
  assert.equal(processor.buffered, ms(50))
  assert.equal(processor.trims, 0)
  processor.push(chunk(ms(10), next))
  next += ms(10)
  assert.equal(processor.buffered, ms(25))
  assert.equal(processor.trims, 1)
  // Playback goes on 25 ms before the end of what arrived, faded in over 2 ms.
  const firstKept = next - ms(25)
  const { left } = render(processor)
  assert.equal(left[ms(2)], firstKept + ms(2))
  assert.equal(left[QUANTUM - 1], firstKept + QUANTUM - 1)
  assert.notEqual(left[0], 1)
})

test('steady 10 ms frames are never trimmed', () => {
  const processor = new Processor()
  let next = 1
  // 10 ms is 3.75 render quanta: frames and quanta interleave as they do live.
  let owed = 0
  for (let frame = 0; frame < 300; frame++) {
    processor.push(chunk(ms(10), next))
    next += ms(10)
    owed += ms(10)
    while (owed >= QUANTUM) {
      render(processor)
      owed -= QUANTUM
    }
  }
  assert.equal(processor.trims, 0)
  assert.equal(processor.underruns, 0)
  assert.ok(processor.buffered <= ms(40), `${processor.buffered} frames buffered`)
})

test('the stats report the trims', () => {
  const processor = new Processor()
  for (let i = 0; i < 6; i++) processor.push(chunk(ms(10), 1))
  globalThis.currentTime = 10
  render(processor)
  const stats = processor.port.posted.find((message) => message.type === 'stats')
  assert.equal(stats.trims, 1)
  assert.equal(typeof stats.bufferedMs, 'number')
  globalThis.currentTime = 0
})
