// Main's voice processes (voiceHost.js), against the fake voice sidecar as a real process.
//   node --test src/main/voiceHost.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { createVoiceRig } from './fakeVoiceHarness.mjs'
import { KILL_AFTER_MS, VOICE_REQUESTS, helloVoice } from './voiceHost.js'

const WINDOW = 7

function collect() {
  const events = []
  const waiting = []
  const deliver = (event) => {
    events.push(event)
    for (const wait of [...waiting]) wait()
  }
  // Resolves once a message named `name` came.
  const until = (name) =>
    new Promise((resolve) => {
      const look = () => {
        if (!events.some((event) => event.name === name)) return
        waiting.splice(waiting.indexOf(look), 1)
        resolve()
      }
      waiting.push(look)
      look()
    })
  return { events, deliver, until }
}

test('with native voice off no process is started', async (t) => {
  const rig = createVoiceRig({ enabled: false })
  t.after(() => rig.cleanup())
  await assert.rejects(rig.host.start(WINDOW, collect()), { message: 'native voice is off' })
  assert.equal(rig.children.length, 0)
})

test('a missing binary is refused before anything is spawned', async (t) => {
  const rig = createVoiceRig({ binary: '/nonexistent/pylon-media-host' })
  t.after(() => rig.cleanup())
  await assert.rejects(rig.host.start(WINDOW, collect()), /no voice sidecar at/)
  assert.equal(rig.children.length, 0)
})

for (const [hello, message] of [
  ['no-voice', 'this sidecar has no voice'],
  ['bad-voice', 'this sidecar has no voice'],
  ['protocol-2', 'voice sidecar speaks protocol 2'],
  ['exit', /voice sidecar exited/]
]) {
  test(`a hello that is ${hello} rejects the start with the process gone`, async (t) => {
    const rig = createVoiceRig({ fake: { hello } })
    t.after(() => rig.cleanup())
    await assert.rejects(rig.host.start(WINDOW, collect()), { message })
    assert.equal(rig.children.length, 1)
    assert.equal(rig.alive(rig.latest()), false)
    assert.equal(rig.host.live().length, 0)
  })
}

test('no hello in time rejects the start, the process closed and gone', async (t) => {
  const rig = createVoiceRig({ fake: { hello: 'silent' }, host: { helloTimeoutMs: 200 } })
  t.after(() => rig.cleanup())
  await assert.rejects(rig.host.start(WINDOW, collect()), {
    message: 'voice sidecar hello timed out'
  })
  assert.equal(rig.alive(rig.latest()), false)
})

test('the start resolves with the pid and the hello lists, kept for the status', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  assert.equal(rig.host.lastVoice(), null)
  const started = await rig.host.start(WINDOW, collect())
  assert.equal(started.pid, rig.latest().pid)
  assert.deepEqual(started.hello, {
    protocol: 1,
    engine: '0.0.0-fake',
    voice: {
      opus: ['speech', 'hifi'],
      noise_suppression: ['off', 'rnnoise', 'standard'],
      echo_reference: ['own', 'loopback']
    }
  })
  assert.deepEqual(rig.host.lastVoice(), started.hello.voice)
  assert.deepEqual(rig.received, [{ hello: { protocol: 1 } }])
})

test('one voice process per window: a second start is refused while one is open', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  await rig.host.start(WINDOW, collect())
  await assert.rejects(rig.host.start(WINDOW, collect()), /already open for this window/)
  assert.equal(rig.children.length, 1)
  // Another window has its own.
  await rig.host.start(WINDOW + 1, collect())
  assert.equal(rig.host.live().length, 2)
})

test('two starts at once for one window make one process', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const outcomes = await Promise.allSettled([
    rig.host.start(WINDOW, collect()),
    rig.host.start(WINDOW, collect())
  ])
  assert.deepEqual(
    outcomes.map((outcome) => outcome.status),
    ['fulfilled', 'rejected']
  )
  assert.match(outcomes[1].reason.message, /already open for this window/)
  assert.equal(rig.children.length, 1)
})

test('a start while the window closes its process waits for it to go', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const first = await rig.host.start(WINDOW, collect())
  const closing = rig.host.close(WINDOW, first.pid)
  const second = await rig.host.start(WINDOW, collect())
  await closing
  assert.notEqual(second.pid, first.pid)
  assert.equal(rig.alive(rig.children[0]), false)
  assert.equal(rig.host.live().length, 1)
})

test('requests are written in the order they come, only to the window that owns the process', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const { pid } = await rig.host.start(WINDOW, collect())
  assert.equal(rig.host.request(WINDOW + 1, pid, 'set_muted', { muted: true }), false)
  assert.equal(rig.host.request(WINDOW, pid + 1, 'set_muted', { muted: true }), false)
  assert.equal(rig.host.request(WINDOW, pid, 'hello', { protocol: 1 }), false)
  assert.equal(rig.host.request(WINDOW, pid, 'close', {}), false)
  assert.equal(rig.host.request(WINDOW, pid, 'set_muted', null), false)
  assert.equal(rig.host.request(WINDOW, pid, 'devices', {}), true)
  assert.equal(rig.host.request(WINDOW, pid, 'set_mic', { gate: true }), true)
  await rig.waitReceived((m) => 'set_mic' in m)
  assert.deepEqual(rig.received, [
    { hello: { protocol: 1 } },
    { devices: {} },
    { set_mic: { gate: true } }
  ])
  // The refused names are not voice requests.
  assert.equal(VOICE_REQUESTS.has('hello'), false)
  assert.equal(VOICE_REQUESTS.has('close'), false)
})

test('every message of the process reaches its window, then exit', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const sink = collect()
  const { pid } = await rig.host.start(WINDOW, sink)
  rig.host.request(WINDOW, pid, 'devices', {})
  rig.control({ emit: { remote_talking: { client: '12', talking: true } } })
  await sink.until('remote_talking')
  await rig.host.close(WINDOW, pid)
  const names = sink.events.map((event) => event.name)
  assert.deepEqual(names, ['devices', 'remote_talking', 'closed', 'exit'])
  assert.ok(sink.events.every((event) => event.pid === pid))
  assert.deepEqual(sink.events[3].body, { code: 0, signal: null })
  assert.equal(sink.events[2].body.reason, 'close')
})

test('close writes close and ends the input; the process is gone when it resolves', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const { pid } = await rig.host.start(WINDOW, collect())
  await rig.host.close(WINDOW, pid)
  assert.deepEqual(rig.received.at(-1), { close: {} })
  assert.deepEqual(rig.latest().exitStatus, { code: 0, signal: null })
  assert.equal(rig.host.request(WINDOW, pid, 'devices', {}), false)
})

test("a process that ignores close is killed after the protocol's 2 s", async (t) => {
  const rig = createVoiceRig({ fake: { close: 'ignore' } })
  t.after(() => rig.cleanup())
  assert.equal(KILL_AFTER_MS, 2000)
  const { pid } = await rig.host.start(WINDOW, collect())
  const asked = Date.now()
  await rig.host.close(WINDOW, pid)
  const took = Date.now() - asked
  assert.deepEqual(rig.latest().exitStatus, { code: null, signal: 'SIGKILL' })
  assert.ok(took >= KILL_AFTER_MS - 50 && took < KILL_AFTER_MS + 1500, `${took} ms`)
})

test("closeOwner closes the window's process whatever its pid, closeAll every one", async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  await rig.host.start(WINDOW, collect())
  await rig.host.closeOwner(WINDOW)
  assert.equal(rig.alive(rig.children[0]), false)
  await rig.host.start(WINDOW, collect())
  await rig.host.start(WINDOW + 1, collect())
  assert.equal(rig.host.live().length, 2)
  await rig.host.closeAll()
  assert.equal(rig.host.live().length, 0)
  assert.ok(rig.children.every((child) => !rig.alive(child)))
})

test('the watch closes the process when the window goes, and is undone at its exit', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  let closeIt = null
  let unwatched = 0
  const watch = (fn) => {
    closeIt = fn
    return () => unwatched++
  }
  await rig.host.start(WINDOW, { deliver: () => {}, watch })
  closeIt()
  await rig.waitExit(rig.latest())
  await new Promise((resolve) => setImmediate(resolve))
  assert.equal(unwatched, 1)
  assert.equal(rig.host.live().length, 0)
})

test('a window that goes while its start waits for the previous process gets none', async (t) => {
  const rig = createVoiceRig({ fake: { close: 'ignore' }, host: { killAfterMs: 300 } })
  t.after(() => rig.cleanup())
  const first = await rig.host.start(WINDOW, collect())
  const closing = rig.host.close(WINDOW, first.pid)
  let closeIt = null
  let unwatched = 0
  const watch = (fn) => {
    closeIt = fn
    return () => unwatched++
  }
  const second = rig.host.start(WINDOW, { deliver: () => {}, watch })
  // Watched from the start: the page reloads (or the window goes) during the wait.
  await new Promise((resolve) => setImmediate(resolve))
  assert.equal(typeof closeIt, 'function')
  closeIt()
  await assert.rejects(second, { message: 'the window went away' })
  await closing
  assert.equal(rig.children.length, 1, 'no process started for it')
  assert.equal(unwatched, 1)
  assert.equal(rig.host.live().length, 0)
  // The next page's start is not refused.
  await rig.host.start(WINDOW, collect())
  assert.equal(rig.host.live().length, 1)
})

test('the last lines of a process that exits at once reach the window before its exit', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  for (let round = 0; round < 3; round++) {
    const sink = collect()
    await rig.host.start(WINDOW, sink)
    // A last line longer than the pipe holds is still being read when the exit comes.
    rig.control({ fatal_exit: 'the microphone session failed '.repeat(8000) })
    await sink.until('exit')
    assert.deepEqual(
      sink.events.map((event) => event.name),
      ['error', 'closed', 'exit'],
      `round ${round}`
    )
  }
})

test('hello.voice counts only with its three lists of strings', () => {
  assert.equal(helloVoice({}), null)
  assert.equal(helloVoice({ voice: { opus: ['speech'] } }), null)
  assert.equal(
    helloVoice({ voice: { opus: [1], noise_suppression: [], echo_reference: [] } }),
    null
  )
  assert.deepEqual(
    helloVoice({
      voice: { opus: ['speech'], noise_suppression: ['off'], echo_reference: ['own'] }
    }),
    { opus: ['speech'], noise_suppression: ['off'], echo_reference: ['own'] }
  )
})

test('nothing written is logged: the host logs only its own lines', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const { pid } = await rig.host.start(WINDOW, collect())
  const secret = 'SECRETSECRETSECRETSECR=='
  rig.host.request(WINDOW, pid, 'recv_key', { sender: '1', format: 1, epoch: 1, key: secret })
  // Not JSON-serialisable: refused without saying what it was.
  const cyclic = { key: secret }
  cyclic.self = cyclic
  assert.equal(rig.host.request(WINDOW, pid, 'recv_key', cyclic), false)
  await rig.host.close(WINDOW, pid)
  assert.ok(rig.logs.length > 0)
  for (const line of rig.logs) assert.ok(!line.includes(secret), line)
  assert.ok(!rig.logs.join('\n').includes('recv_key'))
})
