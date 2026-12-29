import assert from 'node:assert/strict'
import test from 'node:test'

import { createSurface } from '../shell/surface.js'
import { called } from './fakes.mjs'

const VIDEO = 'M7lc1UVf-VE'
const OTHER = 'a_b-c_d-e_f'
const LOAD = { op: 'load', videoId: VIDEO, startMs: 5000, play: true }

// A surface on a clock the test moves. `sent` has what the embed was posted, `emitted` what the
// bundle was told, and `heard` everything else the view was told, in order.
function setup(t, choice = { volume: 100, muted: false, captions: false }) {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_000_000 })
  const sent = []
  const emitted = []
  const heard = []
  const hears =
    (name) =>
    (...args) =>
      heard.push([name, ...args])
  const surface = createSurface({
    choice,
    view: {
      frame: () => ({ postMessage: (m) => sent.push(m) }),
      mount: hears('mount'),
      place: hears('place'),
      emit: (event) => emitted.push(event),
      audible: hears('audible'),
      volumeChosen: hears('volume'),
      captionsChosen: hears('captions')
    }
  })
  const says = (event, info) => surface.message({ event, info })
  return {
    surface,
    emitted,
    heard,
    says,
    // What was sent since the last look, by function.
    sent: () => called(sent.splice(0)),
    args: () => sent.splice(0).map((m) => JSON.parse(m).args),
    statuses: () => emitted.filter((e) => e.event === 'status'),
    // The embed answers and plays what it was asked for.
    play(at = 5) {
      says('onReady')
      says('infoDelivery', { playerState: -1, currentTime: at })
      says('infoDelivery', { playerState: 1, currentTime: at })
    },
    tick: (ms) => t.mock.timers.tick(ms)
  }
}

test('commands wait for the embed to be ready, then go after the subscriptions and the volume', (t) => {
  const s = setup(t, { volume: 30, muted: true, captions: false })
  s.surface.command(LOAD)
  s.surface.command({ op: 'rate', rate: 150 })
  assert.deepEqual(s.heard, [['mount', VIDEO]])
  assert.deepEqual(s.sent(), [])
  s.says('onReady')
  assert.deepEqual(s.sent(), [
    'addEventListener',
    'addEventListener',
    'setVolume',
    'mute',
    'loadVideoById',
    'setVolume',
    'mute',
    'setPlaybackRate'
  ])
  s.surface.command({ op: 'pause' })
  assert.deepEqual(s.sent(), ['pauseVideo'])
})

test('play, pause, seek and rate are dropped while no video is loaded', (t) => {
  const s = setup(t)
  for (const op of [
    { op: 'play' },
    { op: 'pause' },
    { op: 'seek', positionMs: 1 },
    { op: 'rate', rate: 50 }
  ]) {
    s.surface.command(op)
  }
  s.surface.command(LOAD)
  s.play()
  assert.ok(!s.sent().some((f) => ['playVideo', 'pauseVideo', 'seekTo'].includes(f)))
  s.surface.command({ op: 'unload' })
  assert.deepEqual(s.sent(), ['stopVideo'])
  s.surface.command({ op: 'play' })
  assert.deepEqual(s.sent(), [])
})

test('another video uses the embed there is, the same one again gets a new embed', (t) => {
  const s = setup(t)
  s.surface.command(LOAD)
  s.play()
  s.sent()
  s.surface.command({ ...LOAD, videoId: OTHER })
  assert.deepEqual(s.sent(), ['loadVideoById', 'setVolume', 'unMute'])
  assert.equal(s.heard.filter(([name]) => name === 'mount').length, 1)
  s.surface.command({ ...LOAD, videoId: OTHER })
  assert.deepEqual(s.heard.at(-1), ['mount', OTHER])
  assert.deepEqual(s.sent(), [], 'the new embed is not ready yet')
  s.says('onReady')
  assert.ok(s.sent().includes('loadVideoById'))
})

test('after a new embed document nothing is sent until it is ready too', (t) => {
  const s = setup(t)
  s.surface.command(LOAD)
  s.play()
  s.sent()
  s.surface.embedLoaded()
  s.surface.command({ op: 'pause' })
  assert.deepEqual(s.sent(), [])
  s.says('onReady')
  assert.deepEqual(s.sent(), [
    'addEventListener',
    'addEventListener',
    'setVolume',
    'unMute',
    'pauseVideo'
  ])
})

test('while only the position moves the status goes out every 250 ms, the last one included', (t) => {
  const s = setup(t)
  s.surface.command(LOAD)
  s.play()
  const before = s.statuses().length
  for (const currentTime of [5.05, 5.1, 5.15]) {
    s.tick(50)
    s.says('infoDelivery', { currentTime })
  }
  assert.equal(s.statuses().length, before)
  s.tick(99)
  assert.equal(s.statuses().length, before)
  s.tick(1)
  assert.equal(s.statuses().length, before + 1)
  assert.equal(s.statuses().at(-1).positionMs, 5150)
  s.tick(1000)
  assert.equal(s.statuses().length, before + 1, 'nothing new, nothing sent')
})

test('a change of anything but the position goes out at once, and drops the one that waited', (t) => {
  const s = setup(t)
  s.surface.command(LOAD)
  s.play()
  s.says('infoDelivery', { currentTime: 5.1 })
  const before = s.statuses().length
  s.says('infoDelivery', { playerState: 2, currentTime: 5.2 })
  assert.equal(s.statuses().length, before + 1)
  assert.equal(s.statuses().at(-1).state, 'paused')
  s.tick(1000)
  assert.equal(s.statuses().length, before + 1)
})

test('audible is told when it changes: playing, not muted, and over volume 0', (t) => {
  const s = setup(t)
  const heard = () => s.heard.filter(([name]) => name === 'audible').map(([, on]) => on)
  const volume = (volume, muted) => s.surface.command({ op: 'volume', volume, muted })
  s.surface.command(LOAD)
  assert.deepEqual(heard(), [])
  s.play()
  assert.deepEqual(heard(), [true])
  volume(50, false)
  assert.deepEqual(heard(), [true])
  volume(50, true)
  volume(0, false)
  assert.deepEqual(heard(), [true, false])
  volume(10, false)
  assert.deepEqual(heard(), [true, false, true])
  s.says('onStateChange', 2)
  assert.deepEqual(heard(), [true, false, true, false])
  s.says('onStateChange', 1)
  s.surface.command({ op: 'unload' })
  assert.deepEqual(heard(), [true, false, true, false, true, false])
})

test('the volume and subtitles start as given, and are told only when chosen otherwise', (t) => {
  const s = setup(t, { volume: 40, muted: true, captions: true })
  const ready = { event: 'ready', volume: 40, muted: true, captions: true }
  assert.deepEqual(s.surface.readyEvent(), ready)
  s.surface.command({ op: 'volume', volume: 40, muted: true })
  s.surface.command({ op: 'captions', on: true })
  assert.deepEqual(s.heard, [])
  s.surface.command({ op: 'volume', volume: 41, muted: true })
  s.surface.command({ op: 'volume', volume: 41, muted: false })
  s.surface.command({ op: 'captions', on: false })
  assert.deepEqual(s.heard, [
    ['volume', { volume: 41, muted: true }],
    ['volume', { volume: 41, muted: false }],
    ['captions', false]
  ])
  assert.deepEqual(s.surface.readyEvent(), {
    event: 'ready',
    volume: 41,
    muted: false,
    captions: false
  })
})

const EN = { languageCode: 'en', kind: '' }
const apiInfo = (track) => ({ captions: { track, tracklist: [EN] } })

test("subtitles the embed turned on by itself are turned off again, and on when that is the viewer's choice", (t) => {
  const s = setup(t)
  s.surface.command(LOAD)
  s.play()
  s.sent()
  s.says('apiInfoDelivery', apiInfo(EN))
  assert.deepEqual(s.args(), [['captions', 'track', {}]])
  s.says('apiInfoDelivery', apiInfo({}))
  assert.deepEqual(s.args(), [])
  s.surface.command({ op: 'captions', on: true })
  assert.deepEqual(s.args(), [['captions', 'track', { languageCode: 'en' }]])
  s.says('apiInfoDelivery', apiInfo({}))
  assert.deepEqual(s.args(), [['captions', 'track', { languageCode: 'en' }]])
  s.says('apiInfoDelivery', apiInfo(EN))
  assert.deepEqual(s.args(), [])
})

test('subtitles chosen with no video loaded send nothing', (t) => {
  const s = setup(t)
  s.surface.command({ op: 'captions', on: true })
  s.says('onReady')
  assert.ok(!s.sent().includes('setOption'))
})

test('an error of the embed is told once', (t) => {
  const s = setup(t)
  s.surface.command(LOAD)
  s.says('onReady')
  s.says('onError', 150)
  s.says('infoDelivery', { currentTime: 0 })
  assert.deepEqual(
    s.emitted.filter((e) => e.event === 'error'),
    [{ event: 'error', code: 150 }]
  )
})

test('a reset hides the video and stops it', (t) => {
  const s = setup(t)
  s.surface.command({ op: 'place', rect: { x: 1, y: 2, width: 3, height: 4 } })
  s.surface.command(LOAD)
  s.play()
  s.sent()
  s.surface.reset()
  assert.deepEqual(s.sent(), ['stopVideo'])
  assert.deepEqual(
    s.heard.filter(([name]) => name === 'place'),
    [
      ['place', { x: 1, y: 2, width: 3, height: 4 }],
      ['place', null]
    ]
  )
  assert.equal(s.statuses().at(-1).state, 'idle')
})
