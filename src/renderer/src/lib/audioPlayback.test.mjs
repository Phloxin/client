import assert from 'node:assert/strict'
import test from 'node:test'
import {
  AUDIO_VOLUME_KEY,
  barFill,
  createPlaybackOwner,
  createVolumeChannel,
  formatClock,
  isPlayableAudio,
  metaLine,
  parseVolume,
  readVolume,
  seekLabel,
  writeVolume
} from './audioPlayback.js'

test('formatClock', () => {
  assert.equal(formatClock(0), '0:00')
  assert.equal(formatClock(59.9), '0:59')
  assert.equal(formatClock(60), '1:00')
  assert.equal(formatClock(195), '3:15')
  assert.equal(formatClock(3599), '59:59')
  assert.equal(formatClock(3600), '1:00:00')
  assert.equal(formatClock(3600 + 62), '1:01:02')
  assert.equal(formatClock(NaN), '')
  assert.equal(formatClock(Infinity), '')
  assert.equal(formatClock(-1), '')
})

test('isPlayableAudio needs an audio type the decoder does not refuse', () => {
  const answers = { 'audio/ogg': 'probably', 'audio/mpeg': 'maybe', 'audio/x-weird': '' }
  const canPlayType = (t) => answers[t] ?? ''
  assert.equal(isPlayableAudio('audio/ogg', canPlayType), true)
  assert.equal(isPlayableAudio('audio/mpeg', canPlayType), true)
  assert.equal(isPlayableAudio('audio/x-weird', canPlayType), false)
  assert.equal(
    isPlayableAudio('video/mp4', () => 'probably'),
    false
  )
  assert.equal(
    isPlayableAudio('application/octet-stream', () => 'probably'),
    false
  )
  assert.equal(
    isPlayableAudio(undefined, () => 'probably'),
    false
  )
})

test('claiming a second player pauses the first once', () => {
  const owner = createPlaybackOwner()
  let pausedA = 0
  let pausedB = 0
  const a = { pause: () => pausedA++ }
  const b = { pause: () => pausedB++ }
  owner.claim(a)
  owner.claim(a)
  assert.equal(pausedA, 0)
  owner.claim(b)
  assert.equal(pausedA, 1)
  assert.equal(pausedB, 0)
  assert.equal(owner.current(), b)
})

test('releasing a player that is not current does nothing', () => {
  const owner = createPlaybackOwner()
  const a = { pause: () => {} }
  const b = { pause: () => assert.fail('b should not be paused') }
  owner.claim(b)
  owner.release(a)
  assert.equal(owner.current(), b)
  owner.release(b)
  assert.equal(owner.current(), null)
  // With nothing current, a new claim pauses no one.
  owner.claim(a)
  assert.equal(owner.current(), a)
})

test('a volume change reaches every subscriber until it unsubscribes', () => {
  const channel = createVolumeChannel()
  const heardA = []
  const heardB = []
  const offA = channel.subscribe((v) => heardA.push(v))
  channel.subscribe((v) => heardB.push(v))
  channel.publish({ volume: 40, muted: false })
  assert.deepEqual(heardA, [{ volume: 40, muted: false }])
  assert.deepEqual(heardB, [{ volume: 40, muted: false }])
  offA()
  channel.publish({ volume: 40, muted: true })
  assert.equal(heardA.length, 1)
  assert.deepEqual(heardB, [
    { volume: 40, muted: false },
    { volume: 40, muted: true }
  ])
  // Unsubscribing twice is harmless.
  assert.doesNotThrow(offA)
})

test('volume reads the default on missing, broken or out-of-range values', () => {
  const def = { volume: 100, muted: false }
  assert.deepEqual(parseVolume(null), def)
  assert.deepEqual(parseVolume('{broken'), def)
  assert.deepEqual(parseVolume('[]'), def)
  assert.deepEqual(parseVolume(JSON.stringify({ volume: 101, muted: true })), def)
  assert.deepEqual(parseVolume(JSON.stringify({ volume: -1 })), def)
  assert.deepEqual(parseVolume(JSON.stringify({ volume: '50' })), def)
  assert.deepEqual(parseVolume(JSON.stringify({ volume: 40, muted: true })), {
    volume: 40,
    muted: true
  })
  assert.deepEqual(parseVolume(JSON.stringify({ volume: 0, muted: 'yes' })), {
    volume: 0,
    muted: false
  })
})

test('volume round-trips through storage and survives a throwing one', () => {
  const items = new Map()
  const storage = {
    getItem: (k) => items.get(k) ?? null,
    setItem: (k, v) => items.set(k, v)
  }
  writeVolume(storage, { volume: 35, muted: true })
  assert.deepEqual(JSON.parse(items.get(AUDIO_VOLUME_KEY)), { volume: 35, muted: true })
  assert.deepEqual(readVolume(storage), { volume: 35, muted: true })
  const broken = {
    getItem: () => {
      throw new Error('blocked')
    },
    setItem: () => {
      throw new Error('full')
    }
  }
  assert.deepEqual(readVolume(broken), { volume: 100, muted: false })
  assert.doesNotThrow(() => writeVolume(broken, { volume: 1, muted: false }))
})

test('the meta line before and after starting', () => {
  const size = 4.2 * 1024 * 1024
  assert.equal(metaLine({ started: false, currentTime: 0, duration: NaN, size }), '4.2 MB')
  assert.equal(metaLine({ started: false, currentTime: 0, duration: 195, size }), '3:15 · 4.2 MB')
  assert.equal(metaLine({ started: true, currentTime: 42, duration: 195, size }), '0:42 / 3:15')
  assert.equal(metaLine({ started: true, currentTime: 42, duration: Infinity, size }), '0:42')
  assert.equal(metaLine({ started: false, currentTime: 0, duration: NaN }), '')
})

test('seekLabel', () => {
  assert.equal(seekLabel(42, 195), '0:42 of 3:15')
  assert.equal(seekLabel(42, Infinity), '0:42')
})

test('barFill gives played and buffered shares within 0..100', () => {
  assert.deepEqual(barFill(10, NaN), { played: 0, buffered: 0 })
  assert.deepEqual(barFill(10, Infinity), { played: 0, buffered: 0 })
  assert.deepEqual(barFill(25, 100, [[0, 60]]), { played: 25, buffered: 60 })
  // A buffered range the position is not in does not count.
  assert.deepEqual(barFill(25, 100, [[50, 90]]), { played: 25, buffered: 25 })
  assert.deepEqual(barFill(150, 100, [[0, 200]]), { played: 100, buffered: 100 })
  assert.deepEqual(barFill(NaN, 100, []), { played: 0, buffered: 0 })
})
