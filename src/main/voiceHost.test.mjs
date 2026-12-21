// Main's voice processes (voiceHost.js), against the fake voice sidecar as a real process.
//   node --test src/main/voiceHost.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { createVoiceRig } from './fakeVoiceHarness.mjs'
import {
  FRAME_CHANNEL_NAME,
  KILL_AFTER_MS,
  TEST_HOOK_REQUESTS,
  VOICE_REQUESTS,
  helloVideo,
  helloVoice,
  voiceVideoStatus
} from './voiceHost.js'

const WINDOW = 7

function collect() {
  const events = []
  const waiting = []
  const deliver = (event) => {
    events.push(event)
    for (const wait of [...waiting]) wait()
  }
  // Resolves once a message named `name` came; rejects saying so after `timeoutMs`.
  const until = (name, timeoutMs = 3000) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        waiting.splice(waiting.indexOf(look), 1)
        reject(new Error(`no ${name} reached the window in time`))
      }, timeoutMs)
      const look = () => {
        if (!events.some((event) => event.name === name)) return
        clearTimeout(timer)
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
    },
    video: {
      decode: [
        { codec: 'H264', hardware: true, software: true },
        { codec: 'H264High', hardware: true, software: true },
        { codec: 'VP9', hardware: true, software: true },
        { codec: 'AV1', hardware: true, software: true }
      ],
      surfaces: true
    }
  })
  assert.deepEqual(rig.host.lastVoice(), started.hello.voice)
  assert.deepEqual(rig.host.lastVideo(), started.hello.video)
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

test('the test hooks requests reach only a process started with the test hooks', async (t) => {
  const plain = createVoiceRig()
  t.after(() => plain.cleanup())
  const started = await plain.host.start(WINDOW, collect())
  assert.ok(!plain.latest().spawnargs.includes('--test-hooks'))
  for (const name of TEST_HOOK_REQUESTS) {
    assert.equal(plain.host.request(WINDOW, started.pid, name, {}), false, name)
  }

  const hooked = createVoiceRig({ host: { testHooks: () => true } })
  t.after(() => hooked.cleanup())
  const { pid } = await hooked.host.start(WINDOW, collect())
  assert.ok(hooked.latest().spawnargs.includes('--test-hooks'))
  assert.equal(hooked.host.request(WINDOW, pid, 'test_video_source_stats', {}), true)
  assert.equal(hooked.host.request(WINDOW + 1, pid, 'test_video_source_stats', {}), false)
  assert.equal(hooked.host.request(WINDOW, pid, 'test_drop_media', {}), false)
  await hooked.waitReceived((m) => 'test_video_source_stats' in m)
  // A sink's forced failure is a test hook too: written to the hooked process only, and only
  // from the window the process belongs to.
  assert.equal(
    plain.host.request(WINDOW, started.pid, 'test_fail_video', { sink: 57, part: 'sink' }),
    false
  )
  assert.equal(
    hooked.host.request(WINDOW + 1, pid, 'test_fail_video', { sink: 57, part: 'sink' }),
    false
  )
  assert.equal(
    hooked.host.request(WINDOW, pid, 'test_fail_video', { sink: 57, part: 'hardware' }),
    true
  )
  const sent = await hooked.waitReceived((m) => 'test_fail_video' in m)
  assert.deepEqual(sent, { test_fail_video: { sink: 57, part: 'hardware' } })
})

test("the frame channel's name goes only to the window's own process, and only a frame channel's", async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const { pid } = await rig.host.start(WINDOW, collect())
  const name = `pylon-frames-${'0123456789abcdef'.repeat(2)}`
  assert.equal(rig.host.connectFrames(WINDOW + 1, pid, name), false)
  assert.equal(rig.host.connectFrames(WINDOW, pid + 1, name), false)
  for (const bad of [null, '', 'pylon-frames-', `${name}0`, name.toUpperCase(), `x${name}`]) {
    assert.equal(rig.host.connectFrames(WINDOW, pid, bad), false, String(bad))
  }
  // Nor can the renderer write it as a request of its own.
  assert.equal(rig.host.request(WINDOW, pid, 'frame_channel', { name }), false)
  assert.equal(rig.host.connectFrames(WINDOW, pid, name), true)
  const got = await rig.waitReceived((m) => 'frame_channel' in m)
  assert.deepEqual(got, { frame_channel: { name } })
  assert.ok(FRAME_CHANNEL_NAME.test(name))
  await rig.host.close(WINDOW, pid)
  assert.equal(rig.host.connectFrames(WINDOW, pid, name), false)
})

test('every message of the process reaches its window, then exit', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const sink = collect()
  const { pid } = await rig.host.start(WINDOW, sink)
  rig.host.request(WINDOW, pid, 'devices', {})
  // The host relays the process's lines in the order the process wrote them. The fake reads the
  // request on its input and takes the emit on another channel, so which it writes first is
  // known only once the answer to the request is here: the emit waits for it.
  await sink.until('devices')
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

test("the requests for received pictures and a stream's sound reach the process, and an unknown one still does not", async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const { pid } = await rig.host.start(WINDOW, collect())
  for (const name of [
    'add_sink',
    'add_video_sink',
    'remove_sink',
    'set_sink_audio',
    'set_stream_bus'
  ]) {
    assert.equal(VOICE_REQUESTS.has(name), true, name)
    assert.equal(rig.host.request(WINDOW, pid, name, { sink: 1 }), true, name)
  }
  assert.equal(rig.host.request(WINDOW, pid, 'set_video_sink', { sink: 1 }), false)
  assert.equal(rig.host.request(WINDOW, pid, 'add_video_sinks', { sink: 1 }), false)
  // Written as they came: none is refused by the host, whatever the fake says of the bodies.
  await rig.waitReceived((m) => 'set_stream_bus' in m)
  assert.deepEqual(rig.received.map((m) => Object.keys(m)[0]).slice(1), [
    'add_sink',
    'add_video_sink',
    'remove_sink',
    'set_sink_audio',
    'set_stream_bus'
  ])
  // The test hooks' requests are still only the synthetic picture source's and the forced
  // failure of a video sink.
  assert.deepEqual(
    [...TEST_HOOK_REQUESTS],
    ['test_video_source', 'test_video_source_stop', 'test_video_source_stats', 'test_fail_video']
  )
})

test('the messages for a video sink reach the window like any other', async (t) => {
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const sink = collect()
  const { pid } = await rig.host.start(WINDOW, sink)
  rig.control({
    emit: { video_sink_opened: { sink: 57, codec: 'AV1', decoder: 'libdav1d', hardware: false } }
  })
  rig.control({ emit: { video_sink_failed: { sink: 57, reason: 'decoder', message: 'x' } } })
  await sink.until('video_sink_failed')
  const seen = sink.events.filter((event) => event.name.startsWith('video_sink'))
  assert.deepEqual(
    seen.map((event) => event.name),
    ['video_sink_opened', 'video_sink_failed']
  )
  assert.ok(seen.every((event) => event.pid === pid))
  assert.equal(seen[0].body.decoder, 'libdav1d')
  assert.equal(seen[1].body.reason, 'decoder')
})

test('hello.video counts only as the protocol shapes it, and is null otherwise', async (t) => {
  assert.equal(helloVideo({}), null)
  assert.equal(helloVideo({ video: { decode: [] } }), null)
  assert.equal(helloVideo({ video: { decode: 'H264', surfaces: true } }), null)
  assert.equal(
    helloVideo({ video: { decode: [{ codec: 'H264', hardware: true }], surfaces: true } }),
    null
  )
  assert.equal(
    helloVideo({
      video: { decode: [{ codec: 1, hardware: true, software: true }], surfaces: true }
    }),
    null
  )
  const said = {
    decode: [{ codec: 'AV1', hardware: false, software: true }],
    surfaces: false
  }
  const read = helloVideo({ video: { ...said, extra: 1 } })
  assert.deepEqual(read, said)
  assert.notEqual(read.decode[0], said.decode[0], 'a copy')
  assert.deepEqual(helloVideo({ video: { decode: [], surfaces: true } }), {
    decode: [],
    surfaces: true
  })

  // A sidecar with none gives null at the start and in lastVideo.
  const rig = createVoiceRig({ fake: { video: null } })
  t.after(() => rig.cleanup())
  const started = await rig.host.start(WINDOW, collect())
  assert.equal(started.hello.video, null)
  assert.equal(rig.host.lastVideo(), null)
  assert.ok(started.hello.voice)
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

test("status's video: what the last hello said of pictures, the frame bridge, hardware acceleration, GPU compositing and a window's word that it cannot show native pictures", async (t) => {
  assert.deepEqual(
    voiceVideoStatus({
      video: null,
      frameBridge: true,
      hardwareAcceleration: true,
      gpuCompositing: true
    }),
    {
      said: false,
      decode: [],
      surfaces: false,
      frameBridge: true,
      hardwareAcceleration: true,
      gpuCompositing: true,
      notShown: null
    }
  )
  // GPU compositing as Chromium reports it, and the word of a window that found it cannot show
  // native pictures, as given.
  assert.deepEqual(
    voiceVideoStatus({
      video: null,
      frameBridge: true,
      hardwareAcceleration: true,
      gpuCompositing: false,
      notShown: 'this window cannot show native pictures'
    }),
    {
      said: false,
      decode: [],
      surfaces: false,
      frameBridge: true,
      hardwareAcceleration: true,
      gpuCompositing: false,
      notShown: 'this window cannot show native pictures'
    }
  )
  const rig = createVoiceRig()
  t.after(() => rig.cleanup())
  const started = await rig.host.start(WINDOW, {})
  const status = voiceVideoStatus({
    video: rig.host.lastVideo(),
    frameBridge: false,
    hardwareAcceleration: false
  })
  assert.equal(status.said, true)
  assert.equal(status.surfaces, true)
  assert.deepEqual(status.decode, started.hello.video.decode)
  assert.equal(status.frameBridge, false)
  assert.equal(status.hardwareAcceleration, false)
  // A copy: changing it changes nothing the host holds.
  status.decode[0].hardware = 'changed'
  assert.notEqual(rig.host.lastVideo().decode[0].hardware, 'changed')
  await rig.host.closeAll()
})
