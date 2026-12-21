// The renderer's voice process (nativeVoice.js), through main's voice host (main/voiceHost.js)
// and the fake voice sidecar (main/fakeVoiceSidecar.mjs) as a real process, which checks every
// request against PROTOCOL.md and refuses what does not fit.
//   node --test src/renderer/src/lib/soup/nativeVoice.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  TEST_KEY,
  TEST_RECV_KEY,
  callParams,
  createVoiceRig,
  previewParams,
  testTransport
} from '../../../../main/fakeVoiceHarness.mjs'
import {
  ANSWER_TIMEOUT_MS,
  DEVICES_TIMEOUT_MS,
  NATIVE_VOICE_EVENTS,
  STATS_STALL_MS,
  addSinkBody,
  clientIdString,
  keyBody,
  openVoiceBody,
  recvKeyBody,
  refusalOf,
  setMicBody,
  setProfileBody
} from './nativeVoice.js'

const SNOWFLAKE = '1204998712233918464'
// Above 2^53: a JSON number would lose it.
const BIG_SNOWFLAKE = 18446744073709551615n

const turn = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))

function rigFor(t, options) {
  const rig = createVoiceRig(options)
  t.after(() => rig.cleanup())
  return rig
}

// Resolves with the body of the next `name` message of the session.
function next(session, name, timeoutMs = 3000) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`no ${name} in time`)), timeoutMs)
    const off = session.on(name, (body) => {
      clearTimeout(timer)
      off()
      resolve(body)
    })
  })
}

// The requests the fake read, without the hello.
const wire = (rig) => rig.received.filter((message) => !('hello' in message))

// Every log line of the host and of nativeVoice.js, checked for what requests carried.
function assertNothingLogged(rig, ...secrets) {
  for (const line of rig.logs) {
    for (const secret of secrets) assert.ok(!line.includes(secret), `logged: ${line}`)
  }
}

test('every request is written as PROTOCOL.md words it, and the fake takes each', async (t) => {
  const rig = rigFor(t)
  const session = await rig.voice.openCall(
    callParams({ volume: 0.8, input: { device: 'fake_input.analog-stereo' } })
  )
  assert.equal(session.kind, 'call')
  assert.equal(session.state, 'open')
  assert.equal(session.pid, rig.latest().pid)
  assert.equal(await session.start(), true)
  assert.equal(await session.setKey({ format: 1, epoch: 6, key: TEST_KEY }), true)
  assert.equal(await session.setMuted(true), true)
  assert.equal(
    await session.setMic({ noise_suppression: 'standard', gate: true, gate_threshold: 32.5 }),
    true
  )
  assert.equal(
    await session.setDevices({ input: 'fake_input.analog-stereo', output: 'default' }),
    true
  )
  assert.equal(
    await session.addSink({
      sink: 41,
      kind: 'microphone',
      client: BigInt(SNOWFLAKE),
      rtp_parameters: { mid: '3', codecs: [], encodings: [{ ssrc: 30419112 }] },
      gain: 1.5,
      muted: false
    }),
    true
  )
  assert.equal(await session.setStream({ client: SNOWFLAKE, gain: 0.6 }), true)
  assert.equal(await session.setOutput({ volume: 0.8, deafened: true }), true)
  assert.equal(
    await session.recvKey({ sender: BIG_SNOWFLAKE, format: 1, epoch: 6, key: TEST_RECV_KEY }),
    true
  )
  assert.equal(await session.recvKeyRemove({ epoch: 5 }), true)
  assert.equal(await session.recvKeyRemove({ sender: SNOWFLAKE }), true)
  assert.equal(await session.recvKeyRemove(), true)
  assert.equal(
    await session.restartIce({
      transport: 'receive',
      ice_parameters: { usernameFragment: 'q3x', password: 'e9f', iceLite: true }
    }),
    true
  )
  assert.equal(await session.setMonitor(true), true)
  assert.equal(await session.removeSink(41), true)
  const profile = await session.setProfile({
    opus: 'hifi',
    transport: testTransport('new-send'),
    e2ee: { format: 1, epoch: 6, key: TEST_KEY, kid: 3, counter: 99120 }
  })
  assert.equal(profile.opus, 'hifi')
  assert.equal(profile.rtp_parameters.mid, '0')
  const lists = await session.devices()
  assert.equal(lists.inputs[0].id, 'fake_input.analog-stereo')
  await session.close()

  assert.deepEqual(rig.protocolErrors, [])
  assert.deepEqual(wire(rig), [
    {
      open_voice: {
        router_rtp_capabilities: {
          codecs: [{ kind: 'audio', mimeType: 'audio/opus' }],
          headerExtensions: []
        },
        send: {
          transport: testTransport('send-transport'),
          e2ee: {
            format: 1,
            epoch: 5,
            key: TEST_KEY,
            kid: 2,
            counter: 811234,
            source: { tag: 1 }
          },
          opus: 'speech'
        },
        receive: { transport: testTransport('receive-transport') },
        input: { device: 'fake_input.analog-stereo' },
        output: { device: 'default' },
        settings: {
          echo_cancellation: false,
          echo_reference: 'own',
          noise_suppression: 'rnnoise',
          gain_control: false,
          gate: false,
          gate_threshold: 15
        },
        muted: false,
        deafened: false,
        video: false,
        volume: 0.8
      }
    },
    { start: {} },
    { key: { format: 1, epoch: 6, key: TEST_KEY } },
    { set_muted: { muted: true } },
    { set_mic: { noise_suppression: 'standard', gate: true, gate_threshold: 32.5 } },
    {
      set_devices: {
        input: { device: 'fake_input.analog-stereo' },
        output: { device: 'default' }
      }
    },
    {
      add_sink: {
        sink: 41,
        client: SNOWFLAKE,
        kind: 'microphone',
        rtp_parameters: { mid: '3', codecs: [], encodings: [{ ssrc: 30419112 }] },
        gain: 1.5,
        muted: false
      }
    },
    { set_stream: { client: SNOWFLAKE, gain: 0.6 } },
    { set_output: { volume: 0.8, deafened: true } },
    {
      recv_key: { sender: '18446744073709551615', format: 1, epoch: 6, key: TEST_RECV_KEY }
    },
    { recv_key_remove: { epoch: 5 } },
    { recv_key_remove: { sender: SNOWFLAKE } },
    { recv_key_remove: {} },
    {
      restart_ice: {
        transport: 'receive',
        ice_parameters: { usernameFragment: 'q3x', password: 'e9f', iceLite: true }
      }
    },
    { set_monitor: { on: true } },
    { remove_sink: { sink: 41 } },
    {
      set_profile: {
        opus: 'hifi',
        transport: testTransport('new-send'),
        e2ee: { format: 1, epoch: 6, key: TEST_KEY, kid: 3, counter: 99120, source: { tag: 1 } }
      }
    },
    { devices: {} },
    { close: {} }
  ])
  assertNothingLogged(rig, TEST_KEY, TEST_RECV_KEY, 'send-transport', SNOWFLAKE)
})

test('the preview request is written as PROTOCOL.md words it', async (t) => {
  const rig = rigFor(t)
  const session = await rig.voice.openPreview(
    previewParams({ output: 'default', opus: 'hifi', monitor: true })
  )
  assert.equal(session.kind, 'preview')
  assert.deepEqual(session.opened.output, { id: 'fake_output.analog-stereo', name: 'Fake Speaker' })
  await session.setMonitor(false)
  await session.close()
  assert.deepEqual(rig.protocolErrors, [])
  assert.deepEqual(wire(rig), [
    {
      open_voice_preview: {
        input: { device: 'default' },
        settings: {
          echo_cancellation: false,
          echo_reference: 'own',
          noise_suppression: 'rnnoise',
          gain_control: false,
          gate: false,
          gate_threshold: 15
        },
        output: { device: 'default' },
        opus: 'hifi',
        monitor: true
      }
    },
    { set_monitor: { on: false } },
    { close: {} }
  ])
})

test('every message of the process reaches its subscribers, as the sidecar sent it', async (t) => {
  const rig = rigFor(t, { fake: { stats_ms: 0, mic_level_ms: 0, connect: false } })
  const seen = []
  let opened = null
  const session = await rig.voice.openCall(callParams(), {
    onSession: (pending) => {
      for (const name of NATIVE_VOICE_EVENTS) {
        pending.on(name, (body) => seen.push({ name, body }))
      }
      opened = pending
    }
  })
  assert.equal(opened, session)
  const bodies = {
    devices: { inputs: [], outputs: [] },
    devices_changed: { inputs: [{ id: 'a', name: 'A', default: true }], outputs: [] },
    mic_level: {
      level: 41.7,
      gate_open: true,
      gate_gain: 1,
      threshold: 15,
      input_dbfs: -38.2,
      output_dbfs: null
    },
    mic_speaking: { sound: true, talking: true },
    mic_device: { state: 'lost', id: 'x', name: 'X' },
    speaker_device: { state: 'open', id: 'y', name: 'Y' },
    remote_talking: { client: SNOWFLAKE, talking: true },
    video_sink_opened: { sink: 57, codec: 'AV1', decoder: 'av1 (vaapi)', hardware: true },
    video_sink_failed: { sink: 57, reason: 'decoder', message: 'libdav1d: decode' },
    profile_set: { opus: 'hifi', dtls_parameters: {}, rtp_parameters: {} },
    ice_restart: { transport: 'send', outcome: 'failed', reason: 'not connected within 10 s' },
    ice_state: { state: 'disconnected', transport: 'receive' },
    connected: { transport: 'send' },
    stats: { ms_since_open: 12004, mic: null, receive: null, speaker: null },
    error: { message: 'add_sink: sink 41 has mid 3 already', fatal: false, sink: 41 },
    voice_preview_opened: { input: null, output: null }
  }
  for (const [name, body] of Object.entries(bodies)) rig.control({ emit: { [name]: body } })
  await next(session, 'voice_preview_opened')
  await session.close()
  const byName = new Map(seen.map((entry) => [entry.name, entry.body]))
  assert.equal(byName.get('voice_opened').input.id, 'fake_input.analog-stereo')
  for (const [name, body] of Object.entries(bodies)) {
    const got = { ...byName.get(name) }
    assert.equal(typeof got.t_ms, 'number', name)
    delete got.t_ms
    assert.deepEqual(got, body, name)
  }
  assert.equal(byName.get('closed').reason, 'close')
  assert.deepEqual(byName.get('exit'), { code: 0, signal: null })
  // Every event name was heard.
  assert.deepEqual(
    NATIVE_VOICE_EVENTS.filter((name) => !byName.has(name)),
    []
  )
  assert.deepEqual(session.lastMicLevel.level, 41.7)
  assert.deepEqual(session.lastStats.ms_since_open, 12004)
})

test('an event name the protocol does not have cannot be subscribed to', async (t) => {
  const rig = rigFor(t)
  const session = await rig.voice.openCall(callParams())
  assert.throws(() => session.on('mic_levels', () => {}), /no event mic_levels/)
})

for (const [label, options, reason] of [
  ['native voice is off', { enabled: false }, /native voice is off/],
  ['the binary is missing', { binary: '/nonexistent/pylon-media-host' }, /no voice sidecar at/],
  ['the hello is not protocol 1', { fake: { hello: 'protocol-2' } }, /protocol 2/],
  ['the hello has no voice', { fake: { hello: 'no-voice' } }, /has no voice/],
  ['the process exits at the hello', { fake: { hello: 'exit' } }, /exited/],
  ['open_voice is a fatal error', { fake: { open_voice: 'fatal' } }, /open_voice: the router/],
  ['open_voice is refused', { fake: { open_voice: 'refuse' } }, /open_voice: already open/],
  ['the process exits at open_voice', { fake: { open_voice: 'exit' } }, /engine-exited/],
  [
    'no voice_opened comes in time',
    { fake: { open_voice: 'silent' }, voice: { answerTimeoutMs: 200 } },
    /open_voice: no voice_opened in time/
  ],
  [
    'a setting asks for a value hello does not list',
    {
      fake: {
        voice: { opus: ['speech'], noise_suppression: ['off', 'rnnoise'], echo_reference: ['own'] }
      }
    },
    /does not take opus hifi/
  ]
]) {
  test(`open fails when ${label}: one rejection, no process left, nothing logged`, async (t) => {
    const rig = rigFor(t, options)
    const params = callParams()
    if (label.startsWith('a setting')) params.send.opus = 'hifi'
    let failures = 0
    let sessions = 0
    rig.voice.onSession(() => sessions++)
    await assert.rejects(
      rig.voice.openCall(params, {
        onSession: (pending) => pending.onFailure(() => failures++)
      }),
      (err) => {
        assert.match(err.message, /^native voice did not open \(/)
        assert.match(err.message, reason)
        return true
      }
    )
    await turn(50)
    assert.equal(failures, 0)
    assert.equal(sessions, 0)
    assert.equal(rig.voice.current(), null)
    assert.equal(rig.host.live().length, 0)
    assert.ok(rig.children.every((child) => !rig.alive(child)))
    if (options.enabled === false || options.binary) assert.equal(rig.children.length, 0)
    assertNothingLogged(rig, TEST_KEY, 'send-transport', 'receive-transport')
  })
}

test('a request with a field that does not fit is refused before anything is written', async (t) => {
  const rig = rigFor(t)
  await assert.rejects(rig.voice.openCall(callParams({ muted: undefined })), {
    message: 'open_voice: muted is not a boolean'
  })
  assert.equal(rig.children.length, 0)
  const session = await rig.voice.openCall(callParams())
  const before = rig.received.length
  await assert.rejects(session.recvKey({ sender: 12.5, format: 1, epoch: 1, key: TEST_KEY }), {
    message: 'recv_key: sender is not a client id'
  })
  await assert.rejects(session.recvKey({ sender: '1', format: 1, epoch: 1, key: 'not a key' }), {
    message: 'recv_key: key is not base64 of 16 bytes'
  })
  await assert.rejects(session.setMic({ noiseSuppression: 'standard' }), {
    message: 'set_mic: noiseSuppression is not a setting'
  })
  await assert.rejects(session.setMic({ noise_suppression: 'loud' }), {
    message: 'set_mic: this sidecar does not take noise_suppression loud'
  })
  await assert.rejects(
    session.addSink({ sink: 0, client: '1', kind: 'microphone', rtp_parameters: {} }),
    {
      message: 'add_sink: sink is not an integer from 1 to 4294967295'
    }
  )
  await assert.rejects(session.setStream({ client: '1', gain: 3 }), {
    message: 'set_stream: gain is not a number from 0 to 2'
  })
  await assert.rejects(session.restartIce({ transport: 'both', ice_parameters: {} }), {
    message: 'restart_ice: transport is not send or receive'
  })
  // Whatever was written has been read once the fake is flushed.
  await rig.flush()
  assert.equal(rig.received.length, before, 'a refused request was written')
  assertNothingLogged(rig, TEST_KEY)
})

test('requests written before voice_opened arrives are on the wire after it, in order', async (t) => {
  const rig = rigFor(t, { fake: { answer_delay_ms: 150 } })
  let answered = false
  let wrote
  const written = new Promise((resolve) => (wrote = resolve))
  const open = rig.voice.openCall(callParams(), {
    onSession: (pending) => {
      assert.equal(pending.state, 'opening')
      pending.on('voice_opened', () => (answered = true))
      wrote(
        Promise.all([
          pending.recvKey({ sender: SNOWFLAKE, format: 1, epoch: 5, key: TEST_RECV_KEY }),
          pending.addSink({
            sink: 41,
            client: SNOWFLAKE,
            kind: 'microphone',
            rtp_parameters: { mid: '3' }
          }),
          pending.setMuted(true),
          pending.start()
        ])
      )
    }
  })
  const results = await written
  assert.equal(answered, false)
  assert.deepEqual(results, [true, true, true, true])
  await open
  await rig.waitReceived((message) => 'start' in message)
  // A refusal of start would be told after the fake said it read it.
  await rig.flush()
  assert.deepEqual(
    wire(rig).map((message) => Object.keys(message)[0]),
    ['open_voice', 'recv_key', 'add_sink', 'set_muted', 'start']
  )
  // The sidecar read them in that order and took them all.
  assert.deepEqual(rig.protocolErrors, [])
})

test('devices and set_profile resolve with their answers', async (t) => {
  const rig = rigFor(t)
  const session = await rig.voice.openCall(callParams())
  const [first, second] = await Promise.all([session.devices(), session.devices()])
  assert.equal(first.outputs[0].id, 'fake_output.analog-stereo')
  assert.deepEqual(second.inputs, first.inputs)
  const answer = await session.setProfile({
    opus: 'speech',
    transport: testTransport('again'),
    e2ee: { format: 1, epoch: 5, key: TEST_KEY, kid: 4, counter: 1 }
  })
  assert.equal(answer.rtp_parameters.encodings[0].maxBitrate, 96000)
})

test('a refusal that names its request fails that wait only', async (t) => {
  const rig = rigFor(t, { fake: { devices: 'refuse', set_profile: 'refuse' } })
  const session = await rig.voice.openCall(callParams())
  await assert.rejects(session.devices(), { message: 'devices: the lists cannot be read' })
  const profile = {
    opus: 'hifi',
    transport: testTransport('new'),
    e2ee: { format: 1, epoch: 5, key: TEST_KEY, kid: 3, counter: 1 }
  }
  await assert.rejects(session.setProfile(profile), {
    message: 'set_profile: the transport cannot be used'
  })
  // A refusal of another request (start twice) fails no wait and not the session.
  await session.start()
  await session.start()
  await rig.flush()
  assert.equal(rig.protocolErrors.at(-1), 'start: already started')
  assert.equal(session.state, 'open')
  assert.equal(session.failure, null)
})

test('a refused preview fails its wait by the name open_voice_preview, not open_voice', () => {
  assert.equal(refusalOf('open_voice_preview: already open', 'open_voice'), false)
  assert.equal(refusalOf('open_voice_preview: already open', 'open_voice_preview'), true)
  assert.equal(refusalOf('set_muted before voice_opened', 'set_muted'), true)
  assert.equal(refusalOf('devices_changed', 'devices'), false)
  assert.equal(refusalOf(undefined, 'devices'), false)
})

test('the answer waits fail on no answer in time, and the time limits are as documented', async (t) => {
  assert.equal(STATS_STALL_MS, 5000)
  assert.equal(ANSWER_TIMEOUT_MS, 10_000)
  assert.equal(DEVICES_TIMEOUT_MS, 6000)
  const rig = rigFor(t, { fake: { devices: 'silent' }, voice: { devicesTimeoutMs: 150 } })
  const session = await rig.voice.openCall(callParams())
  await assert.rejects(session.devices(), { message: 'devices: no devices in time' })
  assert.equal(session.state, 'open')
})

// The failure signal.

async function openWatched(t, options = {}) {
  const rig = rigFor(t, {
    fake: { stats_ms: 50, mic_level_ms: 0, ...options.fake },
    voice: { statsStallMs: 400, ...options.voice }
  })
  const session = await rig.voice.openCall(callParams())
  const failures = []
  session.onFailure((reason) => failures.push(reason))
  return { rig, session, failures }
}

for (const [label, act, reason] of [
  ['the process exits', (rig) => rig.control({ exit: 4 }), 'engine-exited'],
  ['a fatal error', (rig) => rig.control({ fatal: 'the receive session failed' }), 'engine-error'],
  [
    'closed comes',
    (rig) => rig.control({ emit: { closed: { reason: 'disconnected' } } }),
    'engine-closed-disconnected'
  ],
  ['no stats for the stall time', (rig) => rig.control({ stall: true }), 'engine-stalled']
]) {
  test(`the failure signal fires once when ${label}, and nothing is left running`, async (t) => {
    const { rig, session, failures } = await openWatched(t)
    const changes = []
    rig.voice.onSession((current) => changes.push(current))
    await turn(120)
    act(rig)
    await rig.waitExit(rig.latest(), 4000)
    await turn(600)
    assert.deepEqual(failures, [reason])
    assert.equal(session.failure, reason)
    assert.equal(session.state, 'failed')
    assert.deepEqual(changes, [null])
    assert.equal(rig.voice.current(), null)
    assert.equal(rig.host.live().length, 0)
    // Requests on a failed session write nothing.
    assert.equal(await session.setMuted(true), false)
    // A late subscriber hears it too.
    const late = await new Promise((resolve) => session.onFailure(resolve))
    assert.equal(late, reason)
  })
}

test('the failure signal never fires for devices that come and go or errors that are not fatal', async (t) => {
  const { rig, session, failures } = await openWatched(t)
  const heard = []
  for (const name of ['mic_device', 'speaker_device', 'devices_changed', 'error', 'ice_restart']) {
    session.on(name, () => heard.push(name))
  }
  session.on('ice_state', (body) => heard.push(`ice_state ${body.state}`))
  rig.control({ emit: { mic_device: { state: 'lost', id: 'x', name: null } } })
  rig.control({ emit: { speaker_device: { state: 'lost', id: null, name: null } } })
  rig.control({ emit: { devices_changed: { inputs: [], outputs: [] } } })
  rig.control({
    emit: { error: { message: 'add_sink: sink 41 is added already', fatal: false, sink: 41 } }
  })
  rig.control({ emit: { ice_state: { state: 'disconnected', transport: 'send' } } })
  rig.control({ emit: { ice_restart: { transport: 'send', outcome: 'failed', reason: 'x' } } })
  await session.removeSink(99)
  // The messages come from another process: each must have reached the session, the refusal of
  // remove_sink 99 the second error, before the wait below says anything.
  const all = () =>
    heard.filter((name) => name === 'error').length >= 2 &&
    ['mic_device', 'speaker_device', 'devices_changed', 'ice_state disconnected', 'ice_restart'].every(
      (name) => heard.includes(name)
    )
  for (let waited = 0; !all() && waited < 3000; waited += 5) await turn(5)
  assert.ok(all(), `not every message reached the session: ${heard.join(', ')}`)
  // Longer than the stall time, stats flowing.
  await turn(700)
  assert.deepEqual(failures, [])
  assert.equal(session.state, 'open')
  assert.equal(rig.alive(rig.latest()), true)
})

test('closing is not a failure: close written, the process gone, the session closed', async (t) => {
  const { rig, session, failures } = await openWatched(t)
  const changes = []
  rig.voice.onSession((current) => changes.push(current))
  await session.close()
  assert.deepEqual(rig.received.at(-1), { close: {} })
  assert.deepEqual(rig.latest().exitStatus, { code: 0, signal: null })
  await turn(600)
  assert.deepEqual(failures, [])
  assert.equal(session.state, 'closed')
  assert.deepEqual(changes, [null])
  assert.equal(await session.start(), false)
  // A second close is harmless.
  await session.close()
})

test("a process that ignores close is killed after the protocol's 2 s, and that is no failure", async (t) => {
  const { rig, session, failures } = await openWatched(t, { fake: { close: 'ignore' } })
  const asked = Date.now()
  await session.close()
  assert.ok(Date.now() - asked >= 1900)
  assert.deepEqual(rig.latest().exitStatus, { code: null, signal: 'SIGKILL' })
  assert.deepEqual(failures, [])
})

test('closeOwner and closeAll leave no voice process', async (t) => {
  const { rig, session, failures } = await openWatched(t)
  await rig.host.closeOwner(7)
  await turn(50)
  assert.equal(rig.alive(rig.latest()), false)
  // A close the session did not ask for is a failure to it (a window that is gone hears none).
  assert.deepEqual(failures, ['engine-closed-close'])
  assert.equal(session.state, 'failed')
  const again = createVoiceRig()
  t.after(() => again.cleanup())
  await again.voice.openPreview(previewParams())
  await again.host.closeAll()
  assert.equal(again.host.live().length, 0)
  assert.ok(again.children.every((child) => !again.alive(child)))
})

// One voice process per window.

test('a call started during a preview closes the preview process and starts its own', async (t) => {
  const rig = rigFor(t)
  const changes = []
  rig.voice.onSession((current) => changes.push(current?.kind ?? null))
  const preview = await rig.voice.openPreview(previewParams())
  const previewFailures = []
  preview.onFailure((reason) => previewFailures.push(reason))
  assert.equal(rig.voice.current(), preview)
  await assert.rejects(rig.voice.openPreview(previewParams()), /a preview is already open/)
  const call = await rig.voice.openCall(callParams())
  assert.equal(preview.state, 'closed')
  assert.equal(rig.alive(rig.children[0]), false)
  assert.notEqual(call.pid, preview.pid)
  assert.equal(rig.voice.current(), call)
  assert.deepEqual(previewFailures, [])
  assert.deepEqual(changes, ['preview', null, 'call'])
  await assert.rejects(rig.voice.openPreview(previewParams()), /a call is open/)
  await assert.rejects(rig.voice.openCall(callParams()), /a call is already open/)
  assert.equal(rig.children.length, 2)
  await call.close()
  const after = await rig.voice.openPreview(previewParams())
  assert.equal(rig.children.length, 3)
  assert.equal(after.kind, 'preview')
  assert.deepEqual(rig.protocolErrors, [])
})

test('a call started while a preview is still starting waits for that process to go', async (t) => {
  const rig = rigFor(t)
  const preview = rig.voice.openPreview(previewParams())
  const previewOutcome = preview.then(
    () => null,
    (err) => err
  )
  const call = await rig.voice.openCall(callParams())
  assert.match((await previewOutcome)?.message, /^native voice did not open \(it was closed\)/)
  assert.equal(call.state, 'open')
  assert.equal(rig.host.live().length, 1)
  assert.equal(rig.alive(rig.children[0]), false)
})

test('status says what main says, and all off when it cannot be asked', async (t) => {
  const rig = rigFor(t)
  const before = await rig.voice.status()
  assert.equal(before.enabled, true)
  assert.equal(before.voice, null)
  const session = await rig.voice.openCall(callParams())
  assert.deepEqual((await rig.voice.status()).voice, session.hello.voice)
  const { createNativeVoice } = await import('./nativeVoice.js')
  const none = createNativeVoice({ bridge: () => null })
  assert.deepEqual(await none.status(), {
    enabled: false,
    available: false,
    settingShown: false,
    setting: false,
    override: null,
    voice: null,
    video: null
  })
  await assert.rejects(none.openCall(callParams()), /no bridge to the main process/)
})

// The bodies.

test('client ids become decimal strings; anything that could lose digits is refused', () => {
  assert.equal(clientIdString(SNOWFLAKE), SNOWFLAKE)
  assert.equal(clientIdString(BIG_SNOWFLAKE), '18446744073709551615')
  assert.equal(clientIdString(42), '42')
  assert.equal(clientIdString('007'), '7')
  assert.equal(clientIdString(2 ** 60), null)
  assert.equal(clientIdString(18446744073709551616n), null)
  assert.equal(clientIdString('-1'), null)
  assert.equal(clientIdString(''), null)
  assert.equal(clientIdString(null), null)
})

test('errors about a field never carry its value', () => {
  const secret = 'S3CRETS3CRETS3CRETS3CR=='
  const attempts = [
    () => recvKeyBody({ sender: secret, format: 1, epoch: 1, key: TEST_KEY }),
    () => recvKeyBody({ sender: '1', format: 1, epoch: 1, key: `${secret}x` }),
    () => openVoiceBody({ ...callParams(), send: { ...callParams().send, e2ee: { key: secret } } }),
    () => addSinkBody({ sink: 1, client: secret, kind: 'microphone', rtp_parameters: {} }),
    () => setMicBody({ [secret]: true }),
    () => keyBody({ format: 1, epoch: 6, key: `${secret}x` }),
    () => keyBody({ format: secret, epoch: 6, key: TEST_KEY }),
    () =>
      setProfileBody({
        opus: 'hifi',
        transport: testTransport('t3'),
        e2ee: { format: 1, epoch: 6, key: `${secret}x`, kid: 3, counter: 1 }
      }),
    () =>
      setProfileBody({
        opus: 'hifi',
        transport: testTransport('t3'),
        e2ee: { format: 1, epoch: secret, key: TEST_KEY, kid: 3, counter: 1 }
      })
  ]
  for (const attempt of attempts) {
    assert.throws(attempt, (err) => {
      assert.ok(!err.message.includes(secret.slice(0, 10)), err.message)
      return true
    })
  }
})

test('the microphone e2ee is bound as tag 1, and another binding is refused', () => {
  const body = openVoiceBody(callParams())
  assert.deepEqual(body.send.e2ee.source, { tag: 1 })
  const withStream = callParams()
  withStream.send.e2ee = { ...withStream.send.e2ee, source: { tag: 3, stream_key: 'k' } }
  assert.throws(() => openVoiceBody(withStream), {
    message: "open_voice: send.e2ee.source is not the microphone's"
  })
  const plain = callParams()
  plain.send.e2ee = null
  assert.equal(openVoiceBody(plain).send.e2ee, null)
  const missing = callParams()
  delete missing.send.e2ee
  assert.throws(() => openVoiceBody(missing), { message: 'open_voice: send.e2ee is missing' })
})
