import assert from 'node:assert/strict'
import test from 'node:test'

import { createRouter } from '../shell/router.js'
import { fakeHost } from './fakes.mjs'

const VIDEO = 'M7lc1UVf-VE'

function setup(t, { player = false } = {}) {
  const warned = t.mock.method(console, 'warn', () => {})
  const host = fakeHost()
  const bundle = []
  const shell = []
  const surface = player && {
    command: (op) => shell.push(['command', op]),
    reset: () => shell.push(['reset', host.posted.length]),
    readyEvent: () => ({ event: 'ready', volume: 100, muted: false, captions: false })
  }
  const router = createRouter({
    host,
    toBundle: (message) => bundle.push(message),
    surface: surface || null,
    onTheme: (vars) => shell.push(['theme', vars]),
    onActive: (on) => shell.push(['active', on])
  })
  host.onMessage(router.fromHost)
  return { host, bundle, shell, router, warnings: () => warned.mock.callCount() }
}

test('what a bundle posts goes to the native side as it is, marked as from the bundle', (t) => {
  const s = setup(t)
  const messages = [
    { type: 'ready' },
    { type: 'action', id: 1, data: { type: 'sit' } },
    { type: 'status', busy: true },
    { type: 'sound', name: 'deal' },
    { type: 'fullscreen', on: true },
    // Nothing is checked here, not even this.
    { type: 'nonsense', from: 'shell' },
    'ready',
    null
  ]
  for (const message of messages) s.router.fromBundle(message)
  assert.deepEqual(
    s.host.posted,
    messages.map((message) => [{ from: 'bundle', message }])
  )
})

test('a bundle cannot speak as the page', (t) => {
  const s = setup(t, { player: true })
  s.router.fromBundle({ type: 'audible', on: true })
  s.router.fromBundle({ from: 'shell', message: { type: 'audible', on: true } })
  assert.equal(s.host.posted.length, 2)
  assert.deepEqual(s.host.fromShell(), [])
})

test('the bytes of an input and an export travel beside the JSON', (t) => {
  const s = setup(t)
  const data = new Uint8Array([1, 2, 3])
  s.router.fromBundle({ type: 'input', data })
  s.router.fromBundle({ type: 'export', op: 'save', id: 7, name: 'a.png', data })
  assert.deepEqual(s.host.posted, [
    [{ from: 'bundle', message: { type: 'input' } }, data],
    [{ from: 'bundle', message: { type: 'export', op: 'save', id: 7, name: 'a.png' } }, data]
  ])
  assert.equal(s.host.posted[0][1], data, 'not a copy')
})

test('data that is not a Uint8Array is no bytes, so the check on the other side fails', (t) => {
  const s = setup(t)
  for (const data of [[1, 2], new Uint8Array([1, 2]).buffer, 'x', undefined]) {
    s.router.fromBundle({ type: 'input', data })
  }
  assert.ok(s.host.posted.every((posted) => posted.length === 1))
})

test('an action keeps its data in the JSON', (t) => {
  const s = setup(t)
  s.router.fromBundle({ type: 'action', id: 1, data: [1, 2] })
  assert.deepEqual(s.host.posted[0], [
    { from: 'bundle', message: { type: 'action', id: 1, data: [1, 2] } }
  ])
})

test('what has no JSON form is dropped with a warning', (t) => {
  const s = setup(t)
  const cycle = {}
  cycle.self = cycle
  s.router.fromBundle({ type: 'status', busy: 1n })
  s.router.fromBundle({ type: 'status', busy: cycle })
  assert.deepEqual(s.host.posted, [])
  assert.deepEqual(s.bundle, [])
  assert.equal(s.warnings(), 2)
})

test('an action whose data cannot be carried is rejected, so the bundle does not wait for it', (t) => {
  const s = setup(t)
  const half = '🎲'.slice(0, 1)
  const cannot = [half, `a${half}`, { [half]: 1 }, { a: [{ b: '🎲'.slice(1) }] }, `\\${half}`, 1n]
  for (const [id, data] of cannot.entries()) s.router.fromBundle({ type: 'action', id, data })
  assert.deepEqual(s.host.posted, [])
  assert.deepEqual(
    s.bundle,
    cannot.map((_, id) => ({ type: 'rejected', id, reason: 'invalid' }))
  )
  assert.equal(s.warnings(), cannot.length)
})

test('an action that cannot be carried and has no id to answer is only dropped', (t) => {
  const s = setup(t)
  for (const id of [undefined, '1', -1, 1.5, 2 ** 32, 1n]) {
    s.router.fromBundle({ type: 'action', id, data: '🎲'.slice(1) })
  }
  assert.deepEqual(s.host.posted, [])
  assert.deepEqual(s.bundle, [])
})

test('whole characters, and text that only looks like half of one, are carried as they are', (t) => {
  const s = setup(t)
  const data = ['🎲', '\\ud83c', '\\\\udfb2', '\ud83c\udfb2', 'é']
  s.router.fromBundle({ type: 'action', id: 1, data })
  assert.deepEqual(s.host.posted, [[{ from: 'bundle', message: { type: 'action', id: 1, data } }]])
  assert.deepEqual(s.bundle, [])
})

test('an action over 64 KiB is rejected here and handed to nobody', (t) => {
  const s = setup(t)
  const most = 64 * 1024
  const bare = JSON.stringify({ from: 'bundle', message: { type: 'action', id: 1, data: '' } })
  const room = most - bare.length
  s.router.fromBundle({ type: 'action', id: 1, data: 'x'.repeat(room) })
  assert.equal(s.host.posted.length, 1)
  assert.deepEqual(s.bundle, [])
  s.router.fromBundle({ type: 'action', id: 2, data: 'x'.repeat(room + 1) })
  // Its size is in bytes, of which an é has two.
  s.router.fromBundle({ type: 'action', id: 3, data: 'é'.repeat(room / 2 + 1) })
  s.router.fromBundle({ type: 'action', id: 'x', data: 'x'.repeat(most) })
  assert.equal(s.host.posted.length, 1)
  assert.deepEqual(s.bundle, [
    { type: 'rejected', id: 2, reason: 'too_large' },
    { type: 'rejected', id: 3, reason: 'too_large' }
  ])
  assert.equal(s.warnings(), 3)
})

test('an input over 64 KiB is dropped here', (t) => {
  const s = setup(t)
  const most = 64 * 1024 - JSON.stringify({ from: 'bundle', message: { type: 'input' } }).length
  s.router.fromBundle({ type: 'input', data: new Uint8Array(most) })
  assert.equal(s.host.posted.length, 1)
  s.router.fromBundle({ type: 'input', data: new Uint8Array(most + 1) })
  // Not bytes, so it would travel in the JSON.
  s.router.fromBundle({ type: 'input', data: 'x'.repeat(64 * 1024) })
  assert.equal(s.host.posted.length, 1)
  assert.deepEqual(s.bundle, [])
  assert.equal(s.warnings(), 2)
})

test('an export over 8 MiB is refused here, its bytes handed to nobody', (t) => {
  const s = setup(t)
  const message = { type: 'export', op: 'save', name: 'a.png' }
  const most = 8 * 1024 * 1024
  s.router.fromBundle({ ...message, id: 1, data: new Uint8Array(most) })
  assert.equal(s.host.posted.length, 1)
  assert.equal(s.host.posted[0][1].length, most)
  assert.deepEqual(s.bundle, [])
  s.router.fromBundle({ ...message, id: 2, data: new Uint8Array(most + 1) })
  s.router.fromBundle({ ...message, id: 'x', data: new Uint8Array(most + 1) })
  assert.equal(s.host.posted.length, 1)
  assert.deepEqual(s.bundle, [{ type: 'export', id: 2, ok: false, error: 'export_failed' }])
  assert.equal(s.warnings(), 2)
})

test('an export whose name cannot be carried is refused too', (t) => {
  const s = setup(t)
  const name = `${'🎲'.slice(0, 1)}.png`
  s.router.fromBundle({ type: 'export', op: 'save', id: 3, name, data: new Uint8Array(1) })
  assert.deepEqual(s.host.posted, [])
  assert.deepEqual(s.bundle, [{ type: 'export', id: 3, ok: false, error: 'export_failed' }])
})

test('player ops go to the surface, checked, and not to the native side', (t) => {
  const s = setup(t, { player: true })
  s.router.fromBundle({ type: 'player', op: 'seek', positionMs: 5, extra: 1 })
  s.router.fromBundle({ type: 'player', op: 'load', videoId: '../../x', startMs: 0, play: true })
  assert.deepEqual(s.shell, [['command', { type: 'player', op: 'seek', positionMs: 5 }]])
  assert.deepEqual(s.host.posted, [])
  assert.equal(s.warnings(), 1)
})

test('a lookup goes to the native side, and its answer to the bundle', (t) => {
  const s = setup(t, { player: true })
  const describe = { type: 'player', op: 'describe', id: 3, videoId: VIDEO }
  s.router.fromBundle(describe)
  assert.deepEqual(s.host.posted, [[{ from: 'bundle', message: describe }]])
  assert.deepEqual(s.shell, [])
  const answer = { type: 'player', event: 'described', id: 3, title: 'x', playable: true }
  s.host.say({ to: 'bundle', message: answer })
  assert.deepEqual(s.bundle, [answer])
})

test('player ops of a bundle without the capability go nowhere', (t) => {
  const s = setup(t)
  s.router.fromBundle({ type: 'player', op: 'describe', id: 3, videoId: VIDEO })
  s.router.fromBundle({ type: 'player', op: 'play' })
  assert.deepEqual(s.host.posted, [])
  assert.equal(s.warnings(), 2)
})

test('a bundle that starts over has its surface reset before the native side hears of it', (t) => {
  const s = setup(t, { player: true })
  s.router.fromBundle({ type: 'ready' })
  assert.deepEqual(s.shell, [['reset', 0]])
  assert.equal(s.host.posted.length, 1)
})

test('what the native side has for the bundle reaches it, its bytes as data', (t) => {
  const s = setup(t)
  const data = new Uint8Array([123, 125])
  s.host.say({ to: 'bundle', message: { type: 'state', kind: 'delta', generation: 4 } }, data)
  s.host.say({ to: 'bundle', message: { type: 'ok', id: 1, generation: 4 } })
  assert.deepEqual(s.bundle, [
    { type: 'state', kind: 'delta', generation: 4, data },
    { type: 'ok', id: 1, generation: 4 }
  ])
  assert.deepEqual(s.shell, [])
})

test('the theme is for the page too', (t) => {
  const s = setup(t)
  const theme = { type: 'theme', vars: { '--color-text': 'red' } }
  s.host.say({ to: 'bundle', message: theme })
  assert.deepEqual(s.bundle, [theme])
  assert.deepEqual(s.shell, [['theme', theme.vars]])
})

test('init is followed by the player being ready, for a bundle that has one', (t) => {
  for (const player of [true, false]) {
    const s = setup(t, { player })
    s.host.say({ to: 'bundle', message: { type: 'init', you: '1' } })
    assert.deepEqual(
      s.bundle.map((m) => [m.type, m.event]),
      player
        ? [
            ['init', undefined],
            ['player', 'ready']
          ]
        : [['init', undefined]]
    )
  }
})

test('messages for the page do not reach the bundle', (t) => {
  const s = setup(t)
  s.host.say({ to: 'shell', message: { type: 'active', active: false } })
  s.host.say({ to: 'shell', message: { type: 'other' } })
  assert.deepEqual(s.bundle, [])
  assert.deepEqual(s.shell, [['active', false]])
  assert.equal(s.warnings(), 1)
})
