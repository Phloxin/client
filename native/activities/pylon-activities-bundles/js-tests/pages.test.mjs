// The two pages over stand-ins for the browser: which frame is believed, and what is shown.
import assert from 'node:assert/strict'
import test from 'node:test'

import { mountActivity } from '../shell/activity.js'
import { mountVideo } from '../shell/video.js'
import { EMBED, called, fakeDocument, fakeHost, fakeWindow } from './fakes.mjs'

const VIDEO = 'M7lc1UVf-VE'
const CHOICE = { volume: 100, muted: false, captions: false }

function activityPage(t, player = CHOICE) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000_000 })
  const window = fakeWindow()
  const document = fakeDocument(['bundle', 'player'])
  const host = fakeHost()
  const start = { srcdoc: '<head></head>', player, theme: { '--color-background-soft': '#123' } }
  mountActivity({ window, document, host, start })
  const bundle = document.getElementById('bundle')
  return {
    window,
    document,
    host,
    bundle,
    box: document.getElementById('player'),
    embed: () => document.created.at(-1),
    says: (data, source = bundle.contentWindow) => window.fire('message', { source, data }),
    embedSays(
      event,
      info,
      { origin = EMBED, source = document.created.at(-1).contentWindow } = {}
    ) {
      window.fire('message', { source, origin, data: JSON.stringify({ event, info }) })
    },
    bundleGot: () => bundle.posted.splice(0).map(({ message }) => message)
  }
}

const LOAD = { type: 'player', op: 'load', videoId: VIDEO, startMs: 0, play: true }
const PLACE = { type: 'player', op: 'place', rect: { x: 10, y: 20, width: 640, height: 360 } }

test('the bundle runs in its frame, over the player when it has one', (t) => {
  const page = activityPage(t)
  assert.equal(page.bundle.srcdoc, '<head></head>')
  assert.ok(page.bundle.classes.has('clear'))
  assert.equal(page.document.vars['--color-background-soft'], '#123')
  t.mock.timers.reset()
  const without = activityPage(t, null)
  assert.ok(!without.bundle.classes.has('clear'))
  without.says(LOAD)
  assert.equal(without.document.created.length, 0)
})

test('only the bundle frame is heard as the bundle', (t) => {
  const page = activityPage(t)
  page.says({ type: 'ready' }, {})
  page.says({ type: 'ready' }, page.window)
  page.says(LOAD)
  page.says({ type: 'ready' }, page.embed().contentWindow)
  assert.deepEqual(page.host.posted, [])
  page.says({ type: 'ready' })
  assert.equal(page.host.posted.length, 1)
})

test('only the embed frame at the embed origin is heard as the embed', (t) => {
  const page = activityPage(t)
  page.says(LOAD)
  page.embedSays('onReady', null, { origin: 'https://www.youtube.com' })
  page.embedSays('onReady', null, { origin: 'null', source: page.bundle.contentWindow })
  page.embedSays('onReady', null, { source: {} })
  assert.deepEqual(page.embed().posted, [])
  page.embedSays('onReady')
  const { posted } = page.embed()
  assert.ok(posted.length > 0)
  assert.ok(posted.every(({ origin }) => origin === EMBED))
})

test('the embed is asked to speak every 250 ms from its load until it does', (t) => {
  const page = activityPage(t)
  page.says(LOAD)
  assert.equal(page.embed().src.split('?')[0], `${EMBED}/embed/${VIDEO}`)
  // The embed is told who owns it, so a bundle that speaks to it first is not obeyed.
  assert.equal(new URL(page.embed().src).searchParams.get('origin'), 'https://shell.invalid')
  assert.equal(page.embed().tabIndex, -1)
  page.embed().fire('load')
  t.mock.timers.tick(500)
  const listens = () => called(page.embed().posted.map(({ message }) => message))
  assert.deepEqual(listens(), ['listening', 'listening', 'listening'])
  page.embedSays('initialDelivery', {})
  t.mock.timers.tick(1000)
  assert.equal(listens().length, 3)
})

test('a video loaded again gets a new frame, and the old one is let go', (t) => {
  const page = activityPage(t)
  page.says(LOAD)
  const old = page.embed()
  const oldWindow = old.contentWindow
  old.fire('load')
  page.says(LOAD)
  assert.equal(page.document.created.length, 2)
  assert.ok(old.removed)
  assert.equal(old.listening('load'), 0)
  assert.equal(page.window.listening('message'), 2, 'the bundle and the new embed')
  page.embedSays('onReady', null, { source: oldWindow })
  assert.deepEqual(page.embed().posted, [])
})

test('the video is shown where it is placed, and hidden once the room is over', (t) => {
  const page = activityPage(t)
  page.says(PLACE)
  assert.deepEqual(page.box.style, {
    left: '10px',
    top: '20px',
    width: '640px',
    height: '360px',
    visibility: 'visible'
  })
  page.says({ ...PLACE, rect: null })
  assert.equal(page.box.style.visibility, 'hidden')
  assert.equal(page.box.style.width, '640px')
  page.says(PLACE)
  page.says(LOAD)
  page.embedSays('onReady')
  page.embed().posted.length = 0
  page.host.say({ to: 'shell', message: { type: 'active', active: false } })
  assert.equal(page.box.style.visibility, 'hidden')
  assert.deepEqual(called(page.embed().posted.map(({ message }) => message)), ['stopVideo'])
  page.says(PLACE)
  page.says(LOAD)
  assert.equal(page.box.style.visibility, 'hidden')
})

test('nothing the bundle asks for plays once the room is over', (t) => {
  const page = activityPage(t)
  page.says(LOAD)
  page.embedSays('onReady')
  page.embedSays('infoDelivery', { playerState: -1 })
  page.host.say({ to: 'shell', message: { type: 'active', active: false } })
  const embed = page.embed()
  embed.posted.length = 0
  // The same video, which would get a new frame, and another, which the frame there would load.
  page.says(LOAD)
  page.says({ ...LOAD, videoId: 'dQw4w9WgXcQ' })
  page.says({ type: 'player', op: 'play' })
  page.says({ type: 'player', op: 'seek', positionMs: 5000 })
  assert.equal(page.document.created.length, 1)
  assert.deepEqual(embed.posted, [])
  page.embedSays('infoDelivery', { playerState: 1 })
  assert.deepEqual(page.host.fromShell(), [])
})

test('a page told that the room is over before its bundle runs loads no video', (t) => {
  const page = activityPage(t)
  page.host.say({ to: 'shell', message: { type: 'active', active: false } })
  page.says({ type: 'ready' })
  page.says(LOAD)
  assert.equal(page.document.created.length, 0)
})

test("the native side hears of sound, errors and the viewer's choices, the bundle of the status", (t) => {
  const page = activityPage(t)
  page.says(LOAD)
  page.embedSays('onReady')
  page.embedSays('infoDelivery', { playerState: -1 })
  page.embedSays('infoDelivery', { playerState: 1 })
  page.says({ type: 'player', op: 'volume', volume: 20, muted: false })
  page.says({ type: 'player', op: 'captions', on: true })
  page.embedSays('onError', 150)
  assert.deepEqual(page.host.fromShell(), [
    { type: 'audible', on: true },
    { type: 'volume', volume: 20, muted: false },
    { type: 'captions', on: true },
    { type: 'error', code: 150 }
  ])
  const got = page.bundleGot()
  assert.ok(got.every(({ type }) => type === 'player'))
  assert.deepEqual([...new Set(got.map(({ event }) => event))], ['status', 'error'])
})

test('a new theme changes the page behind the bundle', (t) => {
  const page = activityPage(t)
  const vars = { '--color-background-soft': '#fff' }
  page.host.say({ to: 'bundle', message: { type: 'theme', vars } })
  assert.equal(page.document.vars['--color-background-soft'], '#fff')
  assert.deepEqual(page.bundleGot(), [{ type: 'theme', vars }])
})

function videoPage(t) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000_000 })
  const window = fakeWindow()
  const document = fakeDocument(['video'])
  const host = fakeHost()
  mountVideo({ window, document, host, start: { videoId: VIDEO } })
  const frame = document.getElementById('video')
  return {
    host,
    frame,
    says(event, info, { origin = EMBED, source = frame.contentWindow } = {}) {
      window.fire('message', { source, origin, data: JSON.stringify({ event, info }) })
    }
  }
}

test("a chat's video plays at once, with YouTube's controls and no fullscreen button", (t) => {
  const url = new URL(videoPage(t).frame.src)
  assert.equal(url.origin + url.pathname, `${EMBED}/embed/${VIDEO}`)
  assert.deepEqual(Object.fromEntries(url.searchParams), {
    autoplay: '1',
    enablejsapi: '1',
    rel: '0',
    playsinline: '1',
    fs: '0'
  })
})

test("a chat's video tells its state as it changes, even when it played before it was heard", (t) => {
  const page = videoPage(t)
  page.frame.fire('load')
  page.says('initialDelivery', { playerState: 1, currentTime: 0.4 })
  page.says('infoDelivery', { currentTime: 0.9 })
  page.says('onStateChange', 2)
  page.says('onStateChange', 0)
  assert.deepEqual(
    page.host.fromShell(),
    ['playing', 'paused', 'ended'].map((state) => ({ type: 'state', state }))
  )
})

test("a chat's video asks for its errors once it is ready, and tells each code", (t) => {
  const page = videoPage(t)
  page.frame.fire('load')
  page.says('onReady')
  assert.deepEqual(called(page.frame.posted.map(({ message }) => message)), [
    'listening',
    'addEventListener',
    'addEventListener'
  ])
  page.says('onError', 150, { origin: 'https://example.com' })
  page.says('onError', 150)
  page.says('infoDelivery', {})
  page.says('onError', 5)
  assert.deepEqual(
    page.host.fromShell().filter(({ type }) => type === 'error'),
    [
      { type: 'error', code: 150 },
      { type: 'error', code: 5 }
    ]
  )
})
