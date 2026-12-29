// A call's voice through the native voice process (nativeVoiceCall.js), against the fake voice
// sidecar as a real process behind main's voice host (main/fakeVoiceHarness.mjs), a fake voice
// node and a fake encryption worker that record what is asked of them.
//   node --test src/renderer/src/lib/soup/nativeVoiceCall.test.mjs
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
  nativeMeterReading,
  nativeSettingsChanges,
  nativeVoiceSettingsFor,
  startNativeVoiceCall
} from './nativeVoiceCall.js'
import { createNativePlayout, nativeStreamState } from './nativePlayout.js'
import { createNativeStreamFailures } from './nativeStreams.js'
import { VIDEO_ROUTER, audioRtp, videoRtp } from '../../../../main/fakeVoiceVideoFixtures.mjs'
import {
  decryptDropTotal,
  evaluateNativeSinkHealth,
  nativeConsumerStats,
  nativeProducerStats,
  nativeSinkStats
} from './nativeVoiceStats.js'

const PEER = '1204998712233918464'
const OTHER_KEY = 'ICEiIyQlJicoKSorLC0uLw=='

const turn = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))

async function until(predicate, what, timeoutMs = 3000) {
  const deadline = Date.now() + timeoutMs
  while (!predicate()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`)
    await turn(5)
  }
}

const MIC_SETTINGS = Object.freeze({
  echoCancellation: false,
  noiseSuppression: false,
  autoGainControl: false,
  deviceId: 'default',
  useVolumeGate: false,
  volumeGateThreshold: 15,
  useRnnoise: true,
  hifiVoice: false,
  outputDeviceId: 'default',
  outputVolume: 100
})

// The voice node as soup/index.js gives it: every call recorded in `calls` (and in the shared
// `timeline`), each step able to fail (`fail[name]` an error or a function of the arguments).
function fakeNode(timeline = []) {
  let nextTransport = 1
  let nextSource = 100
  let nextSink = 40
  const calls = []
  const fail = {}
  const state = { canSignal: true }
  const record = (name, ...args) => {
    calls.push({ name, args })
    timeline.push(`node:${name}`)
    const failure = typeof fail[name] === 'function' ? fail[name](...args) : fail[name]
    if (failure) throw failure
  }
  const node = {
    calls,
    made: [],
    fail,
    state,
    timeline,
    named: (name) => calls.filter((c) => c.name === name),
    // A test that receives pictures sets `router` (one with video) and `sinkRtp(source, sink)`.
    routerCapabilities: () =>
      node.router ?? { codecs: [{ kind: 'audio', mimeType: 'audio/opus' }] },
    canSignal: () => state.canSignal,
    createTransport: async (direction) => {
      record('createTransport', direction)
      const id = `t${nextTransport++}`
      node.made.push(id)
      return { id, parameters: testTransport(id) }
    },
    connectTransport: async (id, dtls) => {
      record('connectTransport', id, dtls)
    },
    closeTransport: (id) => {
      calls.push({ name: 'closeTransport', args: [id] })
      timeline.push('node:closeTransport')
    },
    createMicSource: async (transport, rtp, replaces) => {
      record('createMicSource', transport, rtp, replaces)
      return String(nextSource++)
    },
    closeSource: (id) => {
      calls.push({ name: 'closeSource', args: [id] })
    },
    createSink: async (transport, source) => {
      record('createSink', transport, source)
      const sink = nextSink++
      const given = node.sinkRtp?.(source, sink)
      if (given) return { node: sink, rtp_parameters: given }
      return {
        node: sink,
        rtp_parameters: {
          mid: String(sink),
          codecs: [{ mimeType: 'audio/opus', payloadType: 100, clockRate: 48000, channels: 2 }],
          headerExtensions: [],
          encodings: [{ ssrc: 5000 + sink }],
          rtcp: { cname: 'peer', reducedSize: true }
        }
      }
    },
    resumeSink: async (sink) => {
      record('resumeSink', sink)
    },
    closeNode: (sink) => {
      calls.push({ name: 'closeNode', args: [sink] })
    },
    restartIce: async (id) => {
      record('restartIce', id)
      return { usernameFragment: 'u2', password: 'p2', iceLite: true }
    }
  }
  return node
}

// The encryption worker: engine registrations with kids from 2, the receive registration with
// `initial` changes delivered before it resolves.
function fakeE2ee({ initial = [], sending = true } = {}) {
  let nextEngine = 1
  const statusListeners = new Set()
  const e2ee = {
    sending,
    engines: new Map(),
    released: [],
    receive: null,
    receiveReleased: [],
    engineKey: async (onChange) => {
      if (!e2ee.sending) {
        const error = new Error('No key for a native encoder (not-sending)')
        error.code = 'E2EE_NO_ENGINE_KEY'
        throw error
      }
      if (e2ee.refuse) throw e2ee.refuse
      const engine = nextEngine++
      e2ee.engines.set(engine, onChange)
      return { engine, format: 1, epoch: 5, key: TEST_KEY, kid: engine + 1, counter: 700 + engine }
    },
    releaseEngineKey: (engine) => {
      e2ee.engines.delete(engine)
      e2ee.released.push(engine)
    },
    receiveKeys: async (onChange) => {
      if (e2ee.refuseReceive) throw e2ee.refuseReceive
      e2ee.duringReceive?.()
      for (const change of initial) onChange(change)
      e2ee.receive = onChange
      return { engine: 90 }
    },
    releaseReceiveKeys: (engine) => {
      e2ee.receive = null
      e2ee.receiveReleased.push(engine)
    },
    onStatusChange: (listener) => {
      statusListeners.add(listener)
      return () => statusListeners.delete(listener)
    },
    setStatus: () => {
      for (const listener of [...statusListeners]) listener({})
    },
    keyChange: (change) => {
      for (const onChange of e2ee.engines.values()) onChange(change)
    },
    listeners: () => statusListeners.size
  }
  return e2ee
}

const quietLog = () => {
  const lines = []
  return { lines, log: (...p) => lines.push(p.join(' ')), warn: (...p) => lines.push(p.join(' ')) }
}

function setup(t, { fake = {}, voice = {}, initial, sending } = {}) {
  const rig = createVoiceRig({ fake, voice })
  t.after(() => rig.cleanup())
  const timeline = []
  const node = fakeNode(timeline)
  const e2ee = fakeE2ee({ initial, sending })
  const log = quietLog()
  const told = { speaking: [], failures: [], iceFailed: [], states: 0 }
  const hooks = {
    onSpeaking: (body) => told.speaking.push(body),
    onStateChange: () => told.states++,
    onFailure: (reason) => told.failures.push(reason),
    onIceFailed: (which) => told.iceFailed.push(which)
  }
  // Every request written, into the same timeline as the node's steps.
  const request = rig.bridge.request
  rig.bridge.request = (pid, name, body) => {
    timeline.push(`write:${name}`)
    return request(pid, name, body)
  }
  const start = (options = {}) =>
    startNativeVoiceCall({
      voice: rig.voice,
      node,
      e2ee,
      micSettings: MIC_SETTINGS,
      hooks,
      dtls: (parameters) => parameters,
      log,
      keyWaitMs: 300,
      connectTimeoutMs: 1000,
      iceGraceMs: 40,
      iceRestartTimeoutMs: 400,
      ...options
    })
  return { rig, node, e2ee, log, told, hooks, timeline, start }
}

const wire = (rig) => rig.received.filter((m) => !('hello' in m))
const wireNames = (rig) => wire(rig).map((m) => Object.keys(m)[0])
// The playout's requests among `messages`.
const playoutWrites = (messages) => messages.filter((m) => 'set_stream' in m || 'set_output' in m)

// Nothing of an open that failed is left: no process, every transport made closed at the node,
// every engine released, the receive registration released if made.
async function assertNothingLeft({ rig, node, e2ee }) {
  await until(() => rig.children.every((child) => !rig.alive(child)), 'the process to go')
  const closed = new Set(node.named('closeTransport').map((c) => c.args[0]))
  assert.deepEqual(closed, new Set(node.made), 'every transport made is closed')
  assert.equal(e2ee.engines.size, 0, 'every engine released')
  assert.equal(e2ee.receive, null, 'the receive registration released')
}

function assertNoKeyLogged(rig, log) {
  for (const line of [...rig.logs, ...log.lines]) {
    for (const key of [TEST_KEY, TEST_RECV_KEY, OTHER_KEY]) {
      assert.ok(!line.includes(key), `a key in the log: ${line}`)
    }
  }
}

// ---- settings -------------------------------------------------------------------------------

test("the app's microphone settings map onto the process's", () => {
  assert.deepEqual(nativeVoiceSettingsFor(MIC_SETTINGS), {
    opus: 'speech',
    settings: {
      echo_cancellation: false,
      echo_reference: 'own',
      noise_suppression: 'rnnoise',
      gain_control: false,
      gate: false,
      gate_threshold: 15
    },
    input: 'default',
    output: 'default',
    volume: 1
  })
  const other = nativeVoiceSettingsFor({
    ...MIC_SETTINGS,
    echoCancellation: true,
    autoGainControl: true,
    useRnnoise: false,
    noiseSuppression: true,
    useVolumeGate: true,
    volumeGateThreshold: 140,
    hifiVoice: true,
    outputVolume: 250,
    nativeInputDeviceId: 'alsa_input.usb',
    nativeOutputDeviceId: ''
  })
  assert.equal(other.opus, 'hifi')
  assert.equal(other.settings.echo_cancellation, true)
  assert.equal(other.settings.gain_control, true)
  assert.equal(other.settings.noise_suppression, 'standard')
  assert.equal(other.settings.gate, true)
  assert.equal(other.settings.gate_threshold, 100)
  assert.equal(other.input, 'alsa_input.usb')
  assert.equal(other.output, 'default')
  assert.equal(other.volume, 2)
  assert.equal(
    nativeVoiceSettingsFor({ ...MIC_SETTINGS, useRnnoise: false }).settings.noise_suppression,
    'off'
  )
  // AI noise suppression wins over the standard one, as in the Chromium path.
  assert.equal(
    nativeVoiceSettingsFor({ ...MIC_SETTINGS, noiseSuppression: true }).settings.noise_suppression,
    'rnnoise'
  )
})

test('a settings change says only what changed, by tier', () => {
  const base = nativeVoiceSettingsFor(MIC_SETTINGS)
  assert.deepEqual(nativeSettingsChanges(base, base), {})
  assert.deepEqual(
    nativeSettingsChanges(base, nativeVoiceSettingsFor({ ...MIC_SETTINGS, useVolumeGate: true })),
    { mic: { gate: true } }
  )
  assert.deepEqual(
    nativeSettingsChanges(
      base,
      nativeVoiceSettingsFor({ ...MIC_SETTINGS, nativeOutputDeviceId: 'out.usb' })
    ),
    { devices: { output: 'out.usb' } }
  )
  assert.deepEqual(
    nativeSettingsChanges(base, nativeVoiceSettingsFor({ ...MIC_SETTINGS, hifiVoice: true })),
    { opus: 'hifi' }
  )
  // The output volume and Chromium's own device are not the microphone's.
  assert.deepEqual(
    nativeSettingsChanges(
      base,
      nativeVoiceSettingsFor({ ...MIC_SETTINGS, outputVolume: 50, deviceId: 'hash' })
    ),
    {}
  )
})

test("the meter reads the process's mic_level as the Chromium chain's meter does", () => {
  assert.equal(nativeMeterReading(null, true), null)
  assert.deepEqual(
    nativeMeterReading({ level: 41.7, gate_open: false, gate_gain: 0.2, threshold: 30 }, true),
    { level: 41.7, gateOpen: false, gated: true, threshold: 30 }
  )
})

// ---- opening --------------------------------------------------------------------------------

test('the open asks the node and the process in the documented order', async (t) => {
  const s = setup(t, {
    initial: [
      { type: 'add', sender: PEER, format: 1, epoch: 5, key: TEST_RECV_KEY },
      { type: 'add', sender: '77', format: 1, epoch: 5, key: OTHER_KEY }
    ]
  })
  const opening = s.start({
    micSettings: { ...MIC_SETTINGS, nativeInputDeviceId: 'fake_input.analog-stereo' },
    muted: true,
    deafened: true
  })
  const call = await opening.result
  assert.equal(call.live, true)
  assert.equal(call.ready(), true)
  assert.equal(call.sourceId, '100')

  const names = s.node.calls.map((c) => c.name)
  assert.deepEqual(names.slice(0, 2), ['createTransport', 'createTransport'])
  assert.deepEqual(
    s.node.named('createTransport').map((c) => c.args[0]),
    ['Send', 'Receive']
  )
  // ConnectTransport for both, then the source once the send transport connected.
  assert.deepEqual(
    s.node.named('connectTransport').map((c) => c.args[0]),
    ['t1', 't2']
  )
  const source = s.node.named('createMicSource')[0]
  assert.equal(source.args[0], 't1')
  assert.equal(source.args[2], null)
  assert.ok(
    s.timeline.indexOf('write:open_voice') < s.timeline.indexOf('node:connectTransport'),
    'open_voice before ConnectTransport'
  )
  assert.ok(
    s.timeline.indexOf('node:createMicSource') < s.timeline.indexOf('write:start'),
    'CreateSource before start'
  )

  await s.rig.waitReceived((m) => 'start' in m)
  assert.deepEqual(wireNames(s.rig), ['open_voice', 'recv_key', 'recv_key', 'start'])
  const open = wire(s.rig)[0].open_voice
  assert.deepEqual(open.send.e2ee, {
    format: 1,
    epoch: 5,
    key: TEST_KEY,
    kid: 2,
    counter: 701,
    source: { tag: 1 }
  })
  assert.equal(open.send.opus, 'speech')
  assert.equal(open.send.transport.id, 't1')
  assert.equal(open.receive.transport.id, 't2')
  assert.deepEqual(open.input, { device: 'fake_input.analog-stereo' })
  assert.deepEqual(open.output, { device: 'default' })
  assert.equal(open.settings.noise_suppression, 'rnnoise')
  assert.equal(open.muted, true)
  assert.equal(open.deafened, true)
  assert.equal(open.volume, 1)
  assert.deepEqual(wire(s.rig)[1].recv_key, {
    sender: PEER,
    format: 1,
    epoch: 5,
    key: TEST_RECV_KEY
  })
  // A refusal of start would be told after the fake said it read it.
  await s.rig.flush()
  assert.deepEqual(s.rig.protocolErrors, [])
  assertNoKeyLogged(s.rig, s.log)
  call.close()
})

test('a source of ours is replaced when asked (Chromium moving to the native call)', async (t) => {
  const s = setup(t)
  const call = await s.start({ replaces: '17' }).result
  assert.equal(s.node.named('createMicSource')[0].args[2], '17')
  call.close()
})

test('the open waits for the worker to send under a key, and gives up in time', async (t) => {
  const s = setup(t, { sending: false })
  const opening = s.start()
  await turn(30)
  assert.equal(s.rig.children.length, 0, 'no process before the key')
  s.e2ee.sending = true
  s.e2ee.setStatus()
  const call = await opening.result
  assert.equal(call.live, true)
  assert.equal(s.e2ee.listeners(), 0, 'the status listener is gone')
  call.close()

  const late = setup(t, { sending: false })
  await assert.rejects(late.start().result, /no sending key in time/)
  await assertNothingLeft(late)
})

const FAILURES = [
  [
    'the send transport is refused',
    { node: { createTransport: (d) => d === 'Send' && new Error('InvalidState') } }
  ],
  [
    'the receive transport is refused',
    { node: { createTransport: (d) => d === 'Receive' && new Error('at most 4 transports') } }
  ],
  [
    'the worker has no kid left',
    {
      e2ee: {
        refuse: Object.assign(new Error('No key for a native encoder (no-kid)'), {
          code: 'E2EE_NO_ENGINE_KEY'
        })
      }
    }
  ],
  ['the receive registration fails', { e2ee: { refuseReceive: new Error('worker gone') } }],
  ['the sidecar has no voice', { fake: { hello: 'no-voice' } }],
  ['open_voice fails fatally', { fake: { open_voice: 'fatal' } }],
  ['open_voice is refused', { fake: { open_voice: 'refuse' } }],
  ['the process exits at open_voice', { fake: { open_voice: 'exit' } }],
  [
    'the process never answers',
    { fake: { open_voice: 'silent' }, voice: { answerTimeoutMs: 150 } }
  ],
  [
    'a setting the sidecar does not list',
    { fake: { voice: { opus: ['speech'], noise_suppression: ['off'], echo_reference: ['own'] } } }
  ],
  ['the DTLS parameters are not what the node can parse', { dtls: 'default' }],
  ['ConnectTransport fails', { node: { connectTransport: new Error('NotFound') } }],
  ['the send transport never connects', { fake: { connect: false }, connectTimeoutMs: 100 }],
  ['CreateSource fails', { node: { createMicSource: new Error('InvalidArgument') } }]
]

for (const [what, how] of FAILURES) {
  test(`no native voice left when ${what}`, async (t) => {
    const s = setup(t, { fake: how.fake ?? {}, voice: how.voice ?? {} })
    Object.assign(s.node.fail, how.node ?? {})
    Object.assign(s.e2ee, how.e2ee ?? {})
    const options = {}
    if (how.dtls === 'default') options.dtls = undefined
    if (how.connectTimeoutMs) options.connectTimeoutMs = how.connectTimeoutMs
    const opening = s.start(options)
    await assert.rejects(opening.result)
    await assertNothingLeft(s)
    assert.equal(s.node.named('closeSource').length, 0)
    assert.deepEqual(s.told.failures, [], 'a failure before live is no live failure')
    assertNoKeyLogged(s.rig, s.log)
  })
}

test('an open given up while under way leaves nothing and rejects as superseded', async (t) => {
  const s = setup(t, { fake: { answer_delay_ms: 200 } })
  const superseded = new Error('superseded')
  const opening = s.start({ superseded: () => superseded })
  await s.rig.waitReceived((m) => 'open_voice' in m)
  opening.abort()
  await assert.rejects(opening.result, (err) => err === superseded)
  await assertNothingLeft(s)

  // The voice session going meanwhile is the same.
  const gone = setup(t)
  let active = true
  const second = gone.start({ isActive: () => active, superseded: () => superseded })
  await gone.rig.waitReceived((m) => 'open_voice' in m)
  active = false
  await assert.rejects(second.result, (err) => err === superseded)
  await assertNothingLeft(gone)
})

test('an open given up while its process starts writes nothing to it and frees the window at once', async (t) => {
  const s = setup(t)
  let startCalled
  const starting = new Promise((resolve) => (startCalled = resolve))
  const start = s.rig.bridge.start
  s.rig.bridge.start = () => {
    startCalled()
    return start()
  }
  const superseded = new Error('superseded')
  const opening = s.start({ superseded: () => superseded })
  const outcome = opening.result.then(
    () => null,
    (err) => err
  )
  await starting
  opening.abort()
  // Every registration let go at once.
  assert.equal(s.e2ee.engines.size, 0)
  assert.equal(s.e2ee.receive, null)
  // The next session's open is taken at once and opens.
  const next = await s.rig.voice.openCall(callParams())
  assert.equal(next.state, 'open')
  assert.equal(await outcome, superseded)
  await s.rig.waitExit(s.rig.children[0])
  assert.deepEqual(
    wireNames(s.rig).filter((name) => name !== 'close'),
    ['open_voice'],
    "only the next session's open_voice; no key reached the given-up process"
  )
  assert.equal(
    wire(s.rig).find((m) => 'open_voice' in m).open_voice.send.transport.id,
    'send-transport'
  )
  await next.close()
  await assertNothingLeft(s)
})

test('an open given up while a preview is being closed for it leaves nothing either', async (t) => {
  const s = setup(t, { fake: { close: 'ignore' } })
  await s.rig.voice.openPreview(previewParams())
  const superseded = new Error('superseded')
  const opening = s.start({ superseded: () => superseded })
  await s.rig.waitReceived((m) => 'close' in m)
  opening.abort()
  await assert.rejects(opening.result, (err) => err === superseded)
  await assertNothingLeft(s)
  assert.equal(s.rig.children.length, 1, 'no process started for it')
  assert.ok(!s.rig.received.some((m) => 'open_voice' in m))
})

test('a mute while opening reaches the process; mute and speaking once live', async (t) => {
  const s = setup(t, { fake: { answer_delay_ms: 100 } })
  const opening = s.start({ muted: false })
  await s.rig.waitReceived((m) => 'open_voice' in m)
  opening.setMuted(true)
  const call = await opening.result
  await s.rig.waitReceived((m) => m.set_muted?.muted === true)

  const from = s.rig.received.length
  await call.setMuted(false)
  await s.rig.waitReceived((m) => m.set_muted?.muted === false, { from })

  s.rig.control({ emit: { mic_speaking: { sound: true, talking: false } } })
  await until(() => s.told.speaking.length === 1, 'speaking')
  assert.deepEqual(s.told.speaking[0], { sound: true, talking: false })
  assert.deepEqual(call.speaking, { sound: true, talking: false })

  s.rig.control({
    emit: { mic_level: { level: 33, gate_open: true, gate_gain: 1, threshold: 15 } }
  })
  await until(() => call.meter()?.level === 33, 'the meter')
  assert.deepEqual(call.meter(), { level: 33, gateOpen: true, gated: false, threshold: 15 })

  await call.setMonitor(true)
  await s.rig.waitReceived((m) => m.set_monitor?.on === true)
  call.close()
})

// ---- live ---------------------------------------------------------------------------------

test('a live failure is told once, and the source stays for its replacement', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  const sourceId = call.sourceId
  s.rig.control({ exit: 1 })
  await until(() => s.told.failures.length > 0, 'the failure')
  await turn(50)
  assert.deepEqual(s.told.failures, ['engine-exited'])
  assert.equal(call.live, false)
  assert.equal(call.failed, 'engine-exited')

  call.close({ keepSource: true })
  assert.deepEqual(
    s.node.named('closeTransport').map((c) => c.args[0]),
    ['t2'],
    'only the receive transport closes'
  )
  assert.equal(s.node.named('closeSource').length, 0)
  assert.equal(s.e2ee.engines.size, 0)
  assert.equal(s.e2ee.receive, null)
  call.closeSource()
  assert.deepEqual(
    s.node.named('closeSource').map((c) => c.args[0]),
    [sourceId]
  )
  assert.deepEqual(
    s.node.named('closeTransport').map((c) => c.args[0]),
    ['t2', 't1']
  )
})

test('a stalled or fatally failing process is a live failure', async (t) => {
  const stalled = setup(t, { voice: { statsStallMs: 150 } })
  await stalled.start().result
  stalled.rig.control({ stall: true })
  await until(() => stalled.told.failures.length > 0, 'the stall')
  assert.deepEqual(stalled.told.failures, ['engine-stalled'])

  const fatal = setup(t)
  await fatal.start().result
  fatal.rig.control({ fatal: 'the microphone session failed' })
  await until(() => fatal.told.failures.length > 0, 'the fatal error')
  assert.deepEqual(fatal.told.failures, ['engine-error'])
})

test('closing leaves nothing: process, engines, both transports, the source', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  call.close()
  await until(() => !s.rig.alive(s.rig.latest()), 'the process to go')
  assert.deepEqual(
    s.node.named('closeSource').map((c) => c.args[0]),
    ['100']
  )
  assert.deepEqual(
    new Set(s.node.named('closeTransport').map((c) => c.args[0])),
    new Set(['t1', 't2'])
  )
  assert.equal(s.e2ee.engines.size, 0)
  assert.deepEqual(s.e2ee.receiveReleased, [90])
  assert.deepEqual(s.told.failures, [], 'a close is no failure')
})

// ---- settings during a call ---------------------------------------------------------------

test('chain settings, the threshold and devices change live, each by its own request', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  let from = s.rig.received.length

  await call.applySettings({ ...MIC_SETTINGS, useVolumeGate: true, echoCancellation: true })
  await s.rig.waitReceived((m) => 'set_mic' in m, { from })
  assert.deepEqual(wire(s.rig).at(-1).set_mic, { echo_cancellation: true, gate: true })

  from = s.rig.received.length
  await call.setGateThreshold(32.5)
  await s.rig.waitReceived((m) => 'set_mic' in m, { from })
  assert.deepEqual(wire(s.rig).at(-1).set_mic, { gate_threshold: 32.5 })

  from = s.rig.received.length
  await call.applySettings({
    ...MIC_SETTINGS,
    useVolumeGate: true,
    echoCancellation: true,
    volumeGateThreshold: 32.5,
    nativeInputDeviceId: 'fake_input.analog-stereo'
  })
  await s.rig.waitReceived((m) => 'set_devices' in m, { from })
  assert.deepEqual(wire(s.rig).at(-1).set_devices, {
    input: { device: 'fake_input.analog-stereo' }
  })

  from = s.rig.received.length
  await call.setDevices({ output: 'fake_output.analog-stereo' })
  await s.rig.waitReceived((m) => 'set_devices' in m, { from })
  assert.deepEqual(wire(s.rig).at(-1).set_devices, {
    output: { device: 'fake_output.analog-stereo' }
  })

  // Nothing changed: nothing written. Playback-only keys are not the microphone's.
  from = s.rig.received.length
  await call.applySettings({
    ...MIC_SETTINGS,
    useVolumeGate: true,
    echoCancellation: true,
    volumeGateThreshold: 32.5,
    nativeInputDeviceId: 'fake_input.analog-stereo',
    nativeOutputDeviceId: 'fake_output.analog-stereo',
    outputVolume: 40
  })
  // Whatever was written has been read, and every refusal told, once the fake is flushed.
  await s.rig.flush()
  assert.deepEqual(
    s.rig.received.slice(from).filter((m) => !('hello' in m)),
    []
  )
  assert.equal(s.node.named('createTransport').length, 2, 'no new transport')
  assert.equal(s.node.named('createMicSource').length, 1, 'no new source')
  assert.deepEqual(s.told.failures, [])
  assert.deepEqual(s.rig.protocolErrors, [])
  call.close()
})

test('a setting the process does not take is a failure, not an approximation', async (t) => {
  const s = setup(t, {
    fake: {
      voice: {
        opus: ['speech', 'hifi'],
        noise_suppression: ['off', 'rnnoise'],
        echo_reference: ['own']
      }
    }
  })
  const call = await s.start().result
  const from = s.rig.received.length
  await call.applySettings({ ...MIC_SETTINGS, useRnnoise: false, noiseSuppression: true })
  assert.deepEqual(s.told.failures, ['settings-not-taken'])
  await s.rig.flush()
  assert.ok(!s.rig.received.slice(from).some((m) => 'set_mic' in m), 'nothing written')
  call.close()
})

test('a profile change makes a new transport and engine, replaces the source, then lets the old go', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  assert.equal(call.sourceId, '100')
  const changed = call.applySettings({ ...MIC_SETTINGS, hifiVoice: true })
  await s.rig.waitReceived((m) => 'set_profile' in m)
  // The process says the new transport connected.
  s.rig.control({ emit: { connected: { transport: 'send' } } })
  await changed
  await s.rig.waitReceived((m) => 'start' in m, {
    from: s.rig.received.findIndex((m) => 'set_profile' in m)
  })

  const profile = wire(s.rig).find((m) => 'set_profile' in m).set_profile
  assert.equal(profile.opus, 'hifi')
  assert.equal(profile.transport.id, 't3')
  assert.equal(profile.e2ee.kid, 3, 'a kid of its own')
  assert.deepEqual(profile.e2ee.source, { tag: 1 })
  assert.deepEqual(
    s.node.named('connectTransport').map((c) => c.args[0]),
    ['t1', 't2', 't3']
  )
  const [, replacement] = s.node.named('createMicSource')
  assert.equal(replacement.args[0], 't3')
  assert.equal(replacement.args[2], '100', 'the new source replaces the old')
  assert.equal(call.sourceId, '101')
  assert.equal(call.settings.opus, 'hifi')
  assert.deepEqual(
    s.node.named('closeTransport').map((c) => c.args[0]),
    ['t1']
  )
  assert.deepEqual(s.e2ee.released, [1], 'the old engine released')
  assert.deepEqual(s.told.failures, [])
  assert.ok(
    s.timeline.indexOf('node:createMicSource', s.timeline.indexOf('write:set_profile')) <
      s.timeline.lastIndexOf('write:start'),
    'the source before the start'
  )
  call.close()
  assert.ok(s.node.named('closeTransport').some((c) => c.args[0] === 't3'))
})

test('the same profile change asked twice in a row changes the profile once', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  const first = call.applySettings({ ...MIC_SETTINGS, hifiVoice: true })
  // Asked again while the first is under way, as an adopted call and a queued republish do.
  const second = call.applySettings({ ...MIC_SETTINGS, hifiVoice: true })
  await s.rig.waitReceived((m) => 'set_profile' in m)
  s.rig.control({ emit: { connected: { transport: 'send' } } })
  await Promise.all([first, second])

  assert.equal(wire(s.rig).filter((m) => 'set_profile' in m).length, 1)
  assert.equal(s.node.named('createMicSource').length, 2, 'the first source and one replacement')
  assert.equal(call.settings.opus, 'hifi')
  assert.deepEqual(s.told.failures, [])
  call.close()
})

test('a profile change the node refuses a transport for fails the call, the old source kept', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  s.node.fail.createTransport = new Error('at most 4 transports')
  await call.applySettings({ ...MIC_SETTINGS, hifiVoice: true })
  assert.deepEqual(s.told.failures, ['profile-change-failed'])
  assert.equal(call.sourceId, '100')
  assert.ok(!s.rig.received.some((m) => 'set_profile' in m))
  call.close({ keepSource: true })
  call.closeSource()
  assert.deepEqual(
    s.node.named('closeSource').map((c) => c.args[0]),
    ['100']
  )
  assert.deepEqual(
    new Set(s.node.named('closeTransport').map((c) => c.args[0])),
    new Set(['t1', 't2'])
  )
})

test('a profile change the process refuses closes the new transport and fails the call', async (t) => {
  const s = setup(t, { fake: { set_profile: 'refuse' } })
  const call = await s.start().result
  await call.applySettings({ ...MIC_SETTINGS, hifiVoice: true })
  assert.deepEqual(s.told.failures, ['profile-change-failed'])
  assert.equal(call.sourceId, '100')
  assert.deepEqual(
    s.node.named('closeTransport').map((c) => c.args[0]),
    ['t3']
  )
  call.close()
  assert.equal(s.e2ee.engines.size, 0)
})

// ---- ICE ----------------------------------------------------------------------------------

test("a transport disconnected past the grace has its ICE restarted with the node's parameters", async (t) => {
  const s = setup(t)
  const call = await s.start().result
  await until(() => call.receiveConnected, 'the receive transport')
  s.rig.control({ emit: { ice_state: { state: 'disconnected', transport: 'receive' } } })
  await s.rig.waitReceived((m) => 'restart_ice' in m)
  assert.deepEqual(
    s.node.named('restartIce').map((c) => c.args[0]),
    ['t2']
  )
  assert.deepEqual(wire(s.rig).find((m) => 'restart_ice' in m).restart_ice, {
    transport: 'receive',
    ice_parameters: { usernameFragment: 'u2', password: 'p2', iceLite: true }
  })
  await turn(450)
  assert.deepEqual(s.told.iceFailed, [], 'the restart mended it')

  // A short drop mends itself: no restart.
  const send = []
  call.session.on('ice_state', (body) => body.transport === 'send' && send.push(body.state))
  s.rig.control({ emit: { ice_state: { state: 'disconnected', transport: 'send' } } })
  s.rig.control({ emit: { ice_state: { state: 'connected', transport: 'send' } } })
  // Both come from another process: the call has heard them once they are here.
  await until(() => send.includes('connected'), 'both send ice_state messages')
  assert.deepEqual(send, ['disconnected', 'connected'])
  // Past the grace that the drop started.
  await turn(80)
  assert.equal(s.node.named('restartIce').length, 1)
  call.close()
})

test('a restart that fails is told once, for a fresh session', async (t) => {
  const s = setup(t, { fake: { restart_ice: 'silent' } })
  const call = await s.start().result
  await until(() => call.sendConnected, 'the send transport')
  // Disconnected past the grace: restart_ice; the restart ends failed, nothing connected first.
  s.rig.control({ emit: { ice_state: { state: 'disconnected', transport: 'send' } } })
  await s.rig.waitReceived((m) => 'restart_ice' in m)
  s.rig.control({
    emit: {
      ice_restart: { transport: 'send', outcome: 'failed', reason: 'not connected within 10 s' }
    }
  })
  await until(() => s.told.iceFailed.length > 0, 'the failed restart')
  // Past the restart's own time limit too: told once.
  await turn(450)
  assert.deepEqual(s.told.iceFailed, ['send'])
  call.close()
})

// ---- deadlines ----------------------------------------------------------------------------

test('a receive transport that never connects fails the call at the open deadline', async (t) => {
  const s = setup(t, { fake: { connect: 'send' } })
  const call = await s.start({ openDeadlineMs: 300, receiveConnectMs: 100 }).result
  assert.equal(call.live, true, 'live on the send transport')
  assert.deepEqual(s.told.failures, [])
  await until(() => s.told.failures.length > 0, 'the failure', 1000)
  assert.deepEqual(s.told.failures, ['receive-not-connected'])
  call.close({ keepSource: true })
  call.closeSource()

  // One that connects in time is no failure.
  const fine = setup(t)
  const ok = await fine.start({ openDeadlineMs: 300, receiveConnectMs: 100 }).result
  await turn(400)
  assert.deepEqual(fine.told.failures, [])
  ok.close()
})

// Resolves once the process's `connected` for `transport` reached the call.
function receivedConnected(rig, transport) {
  return new Promise((resolve) => {
    const off = rig.bridge.onEvent((event) => {
      if (event?.name !== 'connected' || event.body?.transport !== transport) return
      off()
      setTimeout(resolve, 20)
    })
  })
}

const waitUntil = (at) => turn(Math.max(0, at - Date.now()))

test('a receive transport that connects while CreateSource is under way past the deadline is no failure', async (t) => {
  const s = setup(t, { fake: { connect: 'send' } })
  let entered
  let release
  const entering = new Promise((resolve) => (entered = resolve))
  const held = new Promise((resolve) => (release = resolve))
  const createMicSource = s.node.createMicSource
  s.node.createMicSource = async (...args) => {
    entered()
    await held
    return createMicSource(...args)
  }
  const asked = Date.now()
  const opening = s.start({ openDeadlineMs: 800, receiveConnectMs: 50 })
  await entering
  // The deadline and the receive transport's allowance pass while CreateSource is under way;
  // the receive transport connects after them, before CreateSource answers.
  await waitUntil(asked + 950)
  const connected = receivedConnected(s.rig, 'receive')
  s.rig.control({ emit: { connected: { transport: 'receive' } } })
  await connected
  release()
  const call = await opening.result
  await s.rig.waitReceived((m) => 'start' in m)
  await turn(100)
  assert.equal(call.live, true)
  assert.equal(call.receiveConnected, true)
  assert.deepEqual(s.told.failures, [])
  call.close()
})

test('a slow open gives the receive transport its own allowance from its ConnectTransport', async (t) => {
  for (const connects of [true, false]) {
    const s = setup(t, { fake: { connect: 'send' } })
    const asked = Date.now()
    // Every step before ConnectTransport together takes most of the open's deadline.
    const voice = {
      openCall: async (...args) => {
        const handle = await s.rig.voice.openCall(...args)
        await waitUntil(asked + 800)
        return handle
      }
    }
    const call = await s.start({ voice, openDeadlineMs: 1000, receiveConnectMs: 500 }).result
    assert.equal(call.live, true)
    if (connects) {
      // After the open's deadline, within the allowance.
      await waitUntil(asked + 1100)
      const connected = receivedConnected(s.rig, 'receive')
      s.rig.control({ emit: { connected: { transport: 'receive' } } })
      await connected
      await waitUntil(asked + 1600)
      assert.deepEqual(s.told.failures, [])
      assert.equal(call.live, true)
      call.close()
    } else {
      await waitUntil(asked + 1150)
      assert.deepEqual(s.told.failures, [], 'not at the deadline')
      await until(() => s.told.failures.length > 0, 'the failure', 2000)
      const at = Date.now() - asked
      assert.ok(at >= 1250, `failed at ${at} ms`)
      assert.deepEqual(s.told.failures, ['receive-not-connected'])
      call.close({ keepSource: true })
      call.closeSource()
    }
  }
})

test('an open given up while the node does not answer settles at once and leaves nothing', async (t) => {
  // Within this, well before the voice socket's own request timeout.
  const settles = (result) =>
    Promise.race([
      result.then(
        () => 'live',
        (err) => err
      ),
      turn(1500).then(() => 'unsettled')
    ])
  for (const how of ['abort', 'deadline']) {
    // ConnectTransport never answered.
    const s = setup(t)
    const connecting = []
    s.node.connectTransport = (id) => {
      connecting.push(id)
      return new Promise(() => {})
    }
    const superseded = new Error('superseded')
    const opening = s.start({
      superseded: () => superseded,
      openDeadlineMs: how === 'deadline' ? 600 : 10_000
    })
    if (how === 'abort') {
      await until(() => connecting.length === 2, 'ConnectTransport')
      opening.abort()
    }
    const outcome = await settles(opening.result)
    if (how === 'abort') assert.equal(outcome, superseded)
    else assert.match(String(outcome?.message), /did not go live within 600 ms/)
    await assertNothingLeft(s)
    assert.deepEqual(s.told.failures, [])

    // CreateTransport answered only after the open was given up: what it made is closed.
    const late = setup(t)
    let answer
    const answered = new Promise((resolve) => (answer = resolve))
    const createTransport = late.node.createTransport
    late.node.createTransport = async (direction) => {
      await answered
      return createTransport(direction)
    }
    const second = late.start({
      superseded: () => superseded,
      openDeadlineMs: how === 'deadline' ? 300 : 10_000
    })
    if (how === 'abort') {
      await turn(20)
      second.abort()
    }
    const lateOutcome = await settles(second.result)
    if (how === 'abort') assert.equal(lateOutcome, superseded)
    else assert.match(String(lateOutcome?.message), /did not go live within 300 ms/)
    answer()
    await until(() => late.node.made.length === 2, 'the late transports')
    await assertNothingLeft(late)
  }
})

for (const [what, fake, after] of [
  ['the process never says hello', { hello: 'silent' }, null],
  ['voice_opened never comes', { open_voice: 'silent' }, (m) => 'open_voice' in m],
  ['the send transport never connects', { connect: false }, (m) => 'open_voice' in m]
]) {
  test(`one deadline from the start of the open to live: ${what}`, async (t) => {
    const s = setup(t, { fake })
    const asked = Date.now()
    const opening = s.start({ openDeadlineMs: 300, connectTimeoutMs: 10_000 })
    await assert.rejects(opening.result, /did not go live within 300 ms/)
    const took = Date.now() - asked
    assert.ok(took >= 280 && took < 1500, `${took} ms`)
    if (after) assert.ok(s.rig.received.some(after))
    assert.equal(s.e2ee.engines.size, 0)
    assert.equal(s.e2ee.receive, null)
    assert.deepEqual(s.told.failures, [])
    // The voice host's own hello limit (10 s) bounds a silent hello's process.
    if (!fake.hello) await assertNothingLeft(s)
  })
}

// ---- the input and sinks the process refuses ---------------------------------------------

test('the input lost clears speaking until mic_speaking says otherwise', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  s.rig.control({ emit: { mic_speaking: { sound: true, talking: true } } })
  await until(() => s.told.speaking.length === 1, 'speaking')
  s.rig.control({ emit: { mic_device: { state: 'lost', id: 'usb_in', name: 'Yeti' } } })
  await until(() => s.told.speaking.length === 2, 'the loss')
  assert.deepEqual(s.told.speaking[1], { sound: false, talking: false })
  assert.deepEqual(call.speaking, { sound: false, talking: false })
  s.rig.control({ emit: { mic_device: { state: 'open', id: 'default', name: 'Default' } } })
  s.rig.control({ emit: { mic_speaking: { sound: true, talking: false } } })
  await until(() => s.told.speaking.length === 3, 'speaking again')
  assert.deepEqual(s.told.speaking[2], { sound: true, talking: false })
  call.close()
})

test('mic_speaking while the input is lost is not told; after the next input opens it is', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  s.rig.control({ emit: { mic_speaking: { sound: true, talking: true } } })
  await until(() => s.told.speaking.length === 1, 'speaking')
  s.rig.control({ emit: { mic_device: { state: 'lost', id: 'usb_in', name: 'Yeti' } } })
  // Decided before the loss, written after it.
  s.rig.control({ emit: { mic_speaking: { sound: true, talking: true } } })
  s.rig.control({ emit: { mic_device: { state: 'open', id: 'default', name: 'Default' } } })
  s.rig.control({ emit: { mic_speaking: { sound: false, talking: true } } })
  await until(() => s.told.speaking.length >= 3, 'speaking after the open')
  await turn(50)
  assert.deepEqual(s.told.speaking, [
    { sound: true, talking: true },
    { sound: false, talking: false },
    { sound: false, talking: true }
  ])
  assert.deepEqual(call.speaking, { sound: false, talking: true })
  call.close()
})

test('a sink the process refuses is closed and told once; a second refusal for its source fails the call', async (t) => {
  const s = setup(t, { fake: { add_sink: 'refuse' } })
  const refused = []
  const call = await s.start({
    hooks: { ...s.hooks, onSinkRefused: (body) => refused.push(body) }
  }).result
  // Refused after the sink was made (told) or while it was made (rejected): either way closed.
  const first = await call.receiveMic({ sourceId: '9:3', clientId: PEER }).then(
    (sink) => sink,
    () => null
  )
  await until(
    () => refused.length === 1 || s.node.named('closeNode').length === 1,
    'the refusal',
    1000
  )
  if (first != null) {
    assert.deepEqual(refused, [{ sink: 40, sourceId: '9:3' }])
    call.releaseMic(40, { closeSink: true })
  }
  assert.deepEqual(
    s.node.named('closeNode').map((c) => c.args[0]),
    [40]
  )
  assert.deepEqual(s.told.failures, [])
  // Not removed again: the process never added it.
  await s.rig.flush()
  assert.ok(!s.rig.received.some((m) => 'remove_sink' in m))

  // Another source's first refusal is its own.
  await call.receiveMic({ sourceId: '9:4', clientId: '77' }).catch(() => {})
  await until(() => s.node.named('closeNode').length === 2 || refused.length === 2, 'the other')
  assert.deepEqual(s.told.failures, [])

  // The same source again: the whole voice fails (it moves to Chromium).
  await call.receiveMic({ sourceId: '9:3', clientId: PEER }).catch(() => {})
  await until(() => s.told.failures.length > 0, 'the failure', 1000)
  assert.deepEqual(s.told.failures, ['sink-refused'])
  call.close()
})

test('a restart while the voice socket is down waits for the resume', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  await until(() => call.receiveConnected, 'the receive transport')
  s.node.state.canSignal = false
  const heard = []
  call.session.on('ice_state', (body) => heard.push(body))
  s.rig.control({ emit: { ice_state: { state: 'disconnected', transport: 'receive' } } })
  // It comes from another process: the call has heard it once it is here.
  await until(
    () => heard.some((body) => body.state === 'disconnected' && body.transport === 'receive'),
    'the receive transport disconnected'
  )
  // Past the grace that the drop started.
  await turn(100)
  assert.equal(s.node.named('restartIce').length, 0)
  s.node.state.canSignal = true
  call.afterResume()
  await s.rig.waitReceived((m) => 'restart_ice' in m)
  assert.deepEqual(
    s.node.named('restartIce').map((c) => c.args[0]),
    ['t2']
  )
  call.close()
})

// ---- sinks and keys -----------------------------------------------------------------------

test('a remote microphone: CreateSink on the receive transport, add_sink before the resume', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  let named = null
  const sink = await call.receiveMic({
    sourceId: '9:3',
    clientId: PEER,
    onSink: (node) => (named = node)
  })
  assert.equal(sink, 40)
  assert.equal(named, 40)
  assert.deepEqual(s.node.named('createSink')[0].args, ['t2', '9:3'])
  assert.ok(
    s.timeline.indexOf('write:add_sink') < s.timeline.indexOf('node:resumeSink'),
    'add_sink is written before ConfigureSink resumes the sink'
  )
  await s.rig.waitReceived((m) => 'add_sink' in m)
  const added = wire(s.rig).find((m) => 'add_sink' in m).add_sink
  assert.equal(added.sink, 40)
  assert.equal(added.client, PEER)
  assert.equal(added.gain, 1)
  assert.equal(added.muted, false)
  assert.deepEqual(added.rtp_parameters.encodings, [{ ssrc: 5040 }])

  call.releaseMic(40, { closeSink: true })
  await s.rig.waitReceived((m) => m.remove_sink?.sink === 40)
  assert.deepEqual(
    s.node.named('closeNode').map((c) => c.args[0]),
    [40]
  )
  // The node closed it: remove_sink only.
  const second = await call.receiveMic({ sourceId: '9:4', clientId: PEER })
  call.releaseMic(second)
  await s.rig.waitReceived((m) => m.remove_sink?.sink === second)
  assert.deepEqual(
    s.node.named('closeNode').map((c) => c.args[0]),
    [40]
  )
  await s.rig.flush()
  assert.deepEqual(s.rig.protocolErrors, [])
  call.close()
})

test('a source gone while its sink is made: the sink closed, nothing added', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  await assert.rejects(
    call.receiveMic({ sourceId: '9:3', clientId: PEER, gone: () => true }),
    (err) => err.sourceGone === true
  )
  assert.deepEqual(
    s.node.named('closeNode').map((c) => c.args[0]),
    [40]
  )
  assert.equal(s.node.named('resumeSink').length, 0)
  await s.rig.flush()
  assert.ok(!s.rig.received.some((m) => 'add_sink' in m))

  s.node.fail.resumeSink = new Error('NotFound')
  await assert.rejects(call.receiveMic({ sourceId: '9:5', clientId: PEER }))
  await s.rig.waitReceived((m) => m.remove_sink?.sink === 41)
  assert.deepEqual(
    s.node.named('closeNode').map((c) => c.args[0]),
    [40, 41]
  )
  call.close()
})

test('receive key changes and sending key changes reach the process, never a log', async (t) => {
  const s = setup(t, {
    initial: [{ type: 'add', sender: PEER, format: 1, epoch: 5, key: TEST_RECV_KEY }]
  })
  const call = await s.start().result
  await s.rig.waitReceived((m) => 'start' in m)
  let from = s.rig.received.length
  s.e2ee.receive({ type: 'add', sender: '77', format: 1, epoch: 6, key: OTHER_KEY })
  s.e2ee.receive({ type: 'remove', sender: PEER, epoch: 5 })
  s.e2ee.receive({ type: 'remove-all' })
  await s.rig.waitReceived(
    (m) => 'recv_key_remove' in m && Object.keys(m.recv_key_remove).length === 0,
    { from }
  )
  assert.deepEqual(
    s.rig.received.slice(from).filter((m) => !('hello' in m)),
    [
      { recv_key: { sender: '77', format: 1, epoch: 6, key: OTHER_KEY } },
      { recv_key_remove: { sender: PEER, epoch: 5 } },
      { recv_key_remove: {} }
    ]
  )

  from = s.rig.received.length
  s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 6, key: OTHER_KEY })
  s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 6, key: OTHER_KEY })
  await s.rig.waitReceived((m) => 'key' in m, { from })
  await s.rig.flush()
  assert.deepEqual(
    s.rig.received.slice(from).filter((m) => 'key' in m),
    [{ key: { format: 1, epoch: 6, key: OTHER_KEY } }],
    'the same key once'
  )
  assert.equal(call.live, true)
  assert.deepEqual(s.rig.protocolErrors, [])
  assertNoKeyLogged(s.rig, s.log)

  // Closed: nothing that comes after reaches the process.
  const process = s.rig.latest()
  const engineChange = [...s.e2ee.engines.values()][0]
  const receiveChange = s.e2ee.receive
  call.close()
  await s.rig.waitExit(process)
  // What the call asks main to write, whether or not a process is there to read it.
  const asked = () => s.timeline.filter((entry) => entry.startsWith('write:'))
  const written = asked().length
  engineChange({ type: 'engine-key-changed', format: 1, epoch: 7, key: TEST_RECV_KEY })
  engineChange({ type: 'engine-key-lost' })
  receiveChange({ type: 'add', sender: '78', format: 1, epoch: 6, key: OTHER_KEY })
  await call.setMuted(true)
  await turn(50)
  assert.deepEqual(asked().slice(written), [], 'nothing written after the close')
  assert.equal(s.rig.received.at(-1).close != null, true, 'close is the last line it read')
  assert.equal(s.e2ee.receive, null)
})

test('with no sending key nothing is sent until the next one, whatever the mute', async (t) => {
  const s = setup(t)
  const call = await s.start({ muted: false }).result
  await s.rig.waitReceived((m) => 'start' in m)
  s.rig.control({ emit: { mic_speaking: { sound: true, talking: true } } })
  await until(() => s.told.speaking.length === 1, 'speaking')

  // The key is withdrawn (a channel move, a commit that removes us): muted at once.
  let from = s.rig.received.length
  s.e2ee.keyChange({ type: 'engine-key-lost' })
  await s.rig.waitReceived((m) => m.set_muted?.muted === true, { from })
  assert.equal(call.keyless, true)
  // The speaking ring and SetSpeaking claim no voice; talking is still the user's.
  assert.deepEqual(s.told.speaking.at(-1), { sound: false, talking: true })
  assert.deepEqual(call.speaking, { sound: false, talking: true })
  s.rig.control({ emit: { mic_speaking: { sound: true, talking: false } } })
  await until(() => s.told.speaking.length === 3, 'speaking while keyless')
  assert.deepEqual(s.told.speaking.at(-1), { sound: false, talking: false })

  // The user unmutes meanwhile: the process stays muted.
  await call.setMuted(false)
  await s.rig.flush()
  assert.deepEqual(
    s.rig.received.slice(from).filter((m) => 'set_muted' in m || 'key' in m),
    [{ set_muted: { muted: true } }, { set_muted: { muted: true } }]
  )

  // The next key: written first, then the user's own mute.
  from = s.rig.received.length
  s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 7, key: OTHER_KEY })
  await s.rig.waitReceived((m) => m.set_muted?.muted === false, { from })
  assert.deepEqual(
    s.rig.received.slice(from).filter((m) => 'set_muted' in m || 'key' in m),
    [{ key: { format: 1, epoch: 7, key: OTHER_KEY } }, { set_muted: { muted: false } }]
  )
  assert.equal(call.keyless, false)
  assert.deepEqual(s.told.speaking.at(-1), { sound: true, talking: false })

  // Muted by the user when the key comes back: muted it stays.
  await call.setMuted(true)
  s.e2ee.keyChange({ type: 'engine-key-lost' })
  from = s.rig.received.length
  s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 8, key: TEST_KEY })
  await s.rig.waitReceived((m) => 'key' in m, { from })
  await s.rig.flush()
  assert.ok(!s.rig.received.slice(from).some((m) => m.set_muted?.muted === false))
  assert.equal(call.live, true)
  assert.deepEqual(s.told.failures, [])
  assert.deepEqual(s.rig.protocolErrors, [])
  assertNoKeyLogged(s.rig, s.log)
  call.close()
})

test('a key withdrawn while the call opens is not opened with: the open waits for the next', async (t) => {
  const s = setup(t)
  s.e2ee.duringReceive = () => s.e2ee.keyChange({ type: 'engine-key-lost' })
  const opening = s.start()
  await turn(60)
  assert.equal(s.rig.children.length, 0, 'no process without a key')
  s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 6, key: OTHER_KEY })
  const call = await opening.result
  const open = wire(s.rig)[0].open_voice
  assert.equal(open.send.e2ee.key, OTHER_KEY)
  assert.equal(open.send.e2ee.epoch, 6)
  assert.equal(open.muted, false)
  call.close()

  // No key within the deadline: the open gives up, nothing left.
  const late = setup(t)
  late.e2ee.duringReceive = () => late.e2ee.keyChange({ type: 'engine-key-lost' })
  await assert.rejects(late.start({ openDeadlineMs: 200 }).result, /did not go live within 200 ms/)
  await assertNothingLeft(late)
  assert.equal(late.rig.children.length, 0)
})

test('a key withdrawn after open_voice keeps the process muted until the next one', async (t) => {
  const s = setup(t, { fake: { answer_delay_ms: 100 } })
  let sendConnected = false
  s.rig.bridge.onEvent((event) => {
    if (event.name === 'connected' && event.body.transport === 'send') sendConnected = true
  })
  const opening = s.start({ muted: false })
  await s.rig.waitReceived((m) => 'open_voice' in m)
  s.e2ee.keyChange({ type: 'engine-key-lost' })
  await s.rig.waitReceived((m) => m.set_muted?.muted === true)
  // The open waits for a key once both transports are connected at the node and the send
  // transport says it connected: past that, a start would follow at once.
  await until(
    () => sendConnected && s.node.named('connectTransport').length === 2,
    'the open to reach its wait for a key'
  )
  await s.rig.flush()
  assert.equal(
    s.rig.received.some((m) => 'start' in m),
    false,
    'not live without a key'
  )
  s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 6, key: OTHER_KEY })
  const call = await opening.result
  await s.rig.waitReceived((m) => 'start' in m)
  const names = wireNames(s.rig)
  assert.ok(names.indexOf('key') < names.lastIndexOf('set_muted'), 'the key before the unmute')
  assert.ok(names.lastIndexOf('set_muted') < names.indexOf('start'))
  assert.equal(wire(s.rig).findLast((m) => 'set_muted' in m).set_muted.muted, false)
  call.close()
})

test('a sending key that changes while the call opens is the one the process gets', async (t) => {
  const s = setup(t)
  s.e2ee.duringReceive = () =>
    s.e2ee.keyChange({ type: 'engine-key-changed', format: 1, epoch: 6, key: OTHER_KEY })
  const call = await s.start().result
  await s.rig.waitReceived((m) => 'start' in m)
  const open = wire(s.rig)[0].open_voice
  assert.equal(open.send.e2ee.key, OTHER_KEY)
  assert.equal(open.send.e2ee.epoch, 6)
  assert.equal(open.send.e2ee.kid, 2)
  assert.ok(!wire(s.rig).some((m) => 'key' in m), 'not given twice')
  assertNoKeyLogged(s.rig, s.log)
  call.close()
})

// ---- playout ------------------------------------------------------------------------------

test("a remote microphone's add_sink carries the person's volume and mute for us", async (t) => {
  const s = setup(t)
  const call = await s.start().result
  await call.receiveMic({ sourceId: '9:3', clientId: PEER, gain: 1.6, muted: true })
  await call.receiveMic({ sourceId: '9:4', clientId: '77', gain: 2.5 })
  await s.rig.waitReceived((m) => m.add_sink?.sink === 41)
  const [first, second] = wire(s.rig)
    .filter((m) => 'add_sink' in m)
    .map((m) => m.add_sink)
  assert.equal(first.gain, 1.6)
  assert.equal(first.muted, true)
  assert.equal(second.gain, 2, 'held to the range the process takes')
  assert.equal(second.muted, false)
  await s.rig.flush()
  assert.deepEqual(s.rig.protocolErrors, [])
  call.close()
})

test('the output volume the open is given goes into open_voice', async (t) => {
  const s = setup(t)
  const call = await s.start({ volume: 0.45, deafened: true }).result
  const open = wire(s.rig)[0].open_voice
  assert.equal(open.volume, 0.45)
  assert.equal(open.deafened, true)
  call.close()
})

test('per-person volume and mute, output volume and deafen reach the process during the call', async (t) => {
  const s = setup(t)
  const call = await s.start().result
  const playout = createNativePlayout({ log: s.log })
  const sinks = new Map()
  playout.attach({
    sinks: () => sinks.values(),
    setStream: (params) => call.setStream(params),
    setOutput: (params) => call.setOutput(params)
  })
  const stored = {}
  const sync = (volume, deafened) =>
    playout.sync({ volume, deafened, stateOf: (id) => nativeStreamState(stored[id]) })

  await call.receiveMic({ sourceId: '9:3', clientId: PEER, ...nativeStreamState(stored[PEER]) })
  sinks.set('9:3', { clientId: PEER })
  await s.rig.waitReceived((m) => 'add_sink' in m)
  let from = s.rig.received.length
  sync(1, false)
  await s.rig.waitReceived((m) => 'set_stream' in m, { from })
  assert.deepEqual(playoutWrites(s.rig.received.slice(from)), [
    { set_output: { volume: 1, deafened: false } },
    { set_stream: { client: PEER, gain: 1, muted: false } }
  ])

  // The slider at 150 %, then dragged to 0 (which mutes), then the output at 40 % and deafen.
  from = s.rig.received.length
  stored[PEER] = { volume: 1.5, muted: false }
  sync(1, false)
  stored[PEER] = { volume: 0, muted: true }
  sync(1, false)
  sync(0.4, true)
  sync(0.4, true)
  await s.rig.waitReceived((m) => m.set_output?.deafened === true, { from })
  await s.rig.flush()
  assert.deepEqual(playoutWrites(s.rig.received.slice(from)), [
    { set_stream: { client: PEER, gain: 1.5, muted: false } },
    { set_stream: { client: PEER, gain: 0, muted: true } },
    { set_output: { volume: 0.4, deafened: true } }
  ])
  assert.deepEqual(s.rig.protocolErrors, [])
  assert.deepEqual(s.told.failures, [])

  // Closed: nothing more is written.
  call.close()
  assert.equal(await call.setStream({ client: PEER, gain: 1 }), false)
  assert.equal(await call.setOutput({ volume: 1 }), false)
})

test('remote_talking and speaker_device are told; an output lost and back is no failure', async (t) => {
  const s = setup(t)
  const talked = []
  const devices = []
  const call = await s.start({
    hooks: {
      ...s.hooks,
      onRemoteTalking: (body) => talked.push(body),
      onSpeakerDevice: (body) => devices.push(body)
    }
  }).result
  s.rig.control({ emit: { remote_talking: { client: PEER, talking: true } } })
  s.rig.control({ emit: { remote_talking: { client: PEER, talking: false } } })
  s.rig.control({
    emit: { speaker_device: { state: 'lost', id: 'usb_out', name: 'Headset Earphone' } }
  })
  s.rig.control({
    emit: { speaker_device: { state: 'open', id: 'fake_output.analog-stereo', name: 'Fake' } }
  })
  await until(() => devices.length === 2, 'the speaker_device messages')
  assert.deepEqual(talked, [
    { client: PEER, talking: true },
    { client: PEER, talking: false }
  ])
  assert.deepEqual(devices[0], { state: 'lost', id: 'usb_out', name: 'Headset Earphone' })
  assert.deepEqual(call.speakerDevice, {
    state: 'open',
    id: 'fake_output.analog-stereo',
    name: 'Fake'
  })
  await turn(50)
  assert.deepEqual(s.told.failures, [])
  assert.equal(call.live, true)
  call.close()
})

test('remote_talking drives the talkers stream attenuation reads, per sink', async (t) => {
  const s = setup(t)
  const playout = createNativePlayout({ log: s.log })
  const sinks = new Map()
  let call = null
  const opening = s.start({
    hooks: {
      ...s.hooks,
      onRemoteTalking: ({ client, talking }) => playout.setTalking(client, talking)
    }
  })
  call = await opening.result
  playout.attach({
    sinks: () => sinks.values(),
    setStream: (params) => call.setStream(params),
    setOutput: (params) => call.setOutput(params)
  })
  await call.receiveMic({ sourceId: '9:3', clientId: PEER })
  sinks.set('9:3', { clientId: PEER })
  s.rig.control({ emit: { remote_talking: { client: PEER, talking: true } } })
  await until(() => playout.talkers(true)[0]?.talking === true, 'talking')
  assert.deepEqual(playout.talkers(true), [{ clientId: PEER, talking: true }])
  assert.deepEqual(playout.talkers(false), [{ clientId: PEER, talking: false }])
  s.rig.control({ emit: { remote_talking: { client: PEER, talking: false } } })
  await until(() => playout.talkers(true)[0]?.talking === false, 'not talking')
  call.close()
})

test('stats from the process read as consumers and a producer, and feed the "no audio" check', async (t) => {
  const s = setup(t, { fake: { stats_ms: 0 } })
  const call = await s.start().result
  const sinkNode = await call.receiveMic({ sourceId: '9:3', clientId: PEER })
  const stats = (packets, drops) => ({
    ms_since_open: 2000,
    capture: { overruns: 0, reopens: 0 },
    chain: { erle_db: null, drift_ppm: null },
    mic: {
      opus: 'speech',
      muted: false,
      frames_encoded: 100,
      frames_sent: 90,
      dtx_frames_sent: 2,
      packets_sent: 90,
      bytes_sent: 9000,
      bitrate_bps: 40000,
      encoder_bitrate_bps: 96000,
      loss_fraction: 0,
      packets_lost: 0,
      jitter_ms: 1,
      rtt_ms: 12
    },
    receive: {
      ms_since_open: 1990,
      dtls_version: 'DTLS1_2',
      sinks: [
        {
          sink: sinkNode,
          client: PEER,
          packets,
          bytes: packets * 120,
          loss_fraction: 0,
          nacks: 0,
          decrypt_drops: { no_key: drops, auth: 0, replay: 0, no_trailer: 0, malformed: 0 },
          lost: 0,
          fec_recovered: 0,
          concealed_ms: 0,
          delay_ms: 40,
          target_delay_ms: 40,
          jitter_ms: 2,
          underruns: 0
        }
      ]
    },
    speaker: { lead_ms: 10, underruns: 0 }
  })
  s.rig.control({ emit: { stats: stats(50, 0) } })
  await until(() => call.session.lastStats?.receive?.sinks?.length === 1, 'the stats')
  const sink = nativeSinkStats(call.session.lastStats, sinkNode)
  const consumer = nativeConsumerStats(
    { consumerId: String(sinkNode), clientId: PEER, sinkNode },
    sink
  )
  assert.equal(consumer.owner, PEER)
  assert.equal(consumer.packetsReceived, 50)
  assert.equal(consumer.native, true)
  const producer = nativeProducerStats(call.sourceId, call.session.lastStats.mic)
  assert.equal(producer.producerId, '100')
  assert.equal(producer.packetsSent, 90)

  // Each window read off the process's latest stats, as soup's check does: decrypt drops that
  // grow in two windows in a row make the sink again (its owner silent, so no packets is fine).
  const health = {}
  const window = () => {
    const reading = nativeSinkStats(call.session.lastStats, sinkNode)
    return evaluateNativeSinkHealth(health, {
      packets: reading.packets,
      decryptDrops: decryptDropTotal(reading.decrypt_drops),
      delayMs: reading.delay_ms,
      expectsAudio: false
    })
  }
  assert.equal(window(), null, 'the baseline')
  const results = []
  for (const drops of [4, 9]) {
    s.rig.control({ emit: { stats: stats(50, drops) } })
    await until(
      () => nativeSinkStats(call.session.lastStats, sinkNode)?.decrypt_drops.no_key === drops,
      'the next stats'
    )
    results.push(window())
  }
  assert.equal(results[0], null)
  assert.match(results[1], /decrypt drops/)
  call.close()
})

test('the playout moves from one call to the next with every setting, as a swap does', async (t) => {
  const s = setup(t)
  const first = await s.start().result
  const playout = createNativePlayout({ log: s.log })
  const stored = { [PEER]: { volume: 0.3, muted: false } }
  const sinks = new Map([['9:3', { clientId: PEER }]])
  // What the playout asks of each call.
  const asked = []
  const targetOf = (call) => ({
    sinks: () => sinks.values(),
    setStream: (params) => {
      asked.push({ call, setStream: params })
      return call.setStream(params)
    },
    setOutput: (params) => {
      asked.push({ call, setOutput: params })
      return call.setOutput(params)
    }
  })
  const sync = () =>
    playout.sync({ volume: 0.7, deafened: true, stateOf: (id) => nativeStreamState(stored[id]) })
  playout.attach(targetOf(first))
  playout.setTalking(PEER, true)
  sync()
  await s.rig.waitReceived((m) => 'set_stream' in m)

  // The call's voice moves to Chromium: the playout lets go, nothing more reaches the process
  // and nobody counts as talking for the duck.
  playout.detach()
  first.close()
  const askedOfFirst = asked.filter((entry) => entry.call === first).length
  stored[PEER] = { volume: 1.8, muted: false }
  sync()
  assert.deepEqual(playout.talkers(true), [])
  assert.equal(
    asked.filter((entry) => entry.call === first).length,
    askedOfFirst,
    'the playout asked the call it let go of'
  )

  // And back to a native call: it gets the output and the person's current state at once.
  const second = setup(t)
  const call = await second.start().result
  playout.attach(targetOf(call))
  sync()
  await second.rig.waitReceived((m) => 'set_stream' in m)
  assert.deepEqual(playoutWrites(second.rig.received), [
    { set_output: { volume: 0.7, deafened: true } },
    { set_stream: { client: PEER, gain: 1.8, muted: false } }
  ])
  await second.rig.flush()
  assert.deepEqual(second.rig.protocolErrors, [])
  call.close()
})

test('the meter reads silence once the input is lost or its readings stop, and comes back', async (t) => {
  const s = setup(t, { fake: { mic_level_ms: 0 } })
  let clock = 1000
  const call = await s.start({ now: () => clock, meterStaleMs: 200 }).result
  assert.equal(call.meter(), null, 'nothing before the first reading')
  const level = (value) =>
    s.rig.control({
      emit: { mic_level: { level: value, gate_open: true, gate_gain: 1, threshold: 15 } }
    })
  level(40)
  await until(() => call.meter()?.level === 40, 'the first reading')
  assert.deepEqual(call.meter(), { level: 40, gateOpen: true, gated: false, threshold: 15 })

  // No reading for longer than the limit: silence, in the same shape.
  clock += 201
  assert.deepEqual(call.meter(), { level: 0, gateOpen: true, gated: false, threshold: 15 })
  level(35)
  await until(() => call.meter()?.level === 35, 'live again')

  // The input lost: silence at once, whatever the time.
  s.rig.control({ emit: { mic_device: { state: 'lost', id: 'usb_in', name: 'Yeti' } } })
  await until(() => call.meter()?.level === 0, 'silence after the loss')
  level(22)
  await until(() => call.meter()?.level === 22, 'live with the next reading')
  call.close()
})

test('a stale reading closes the gate while the gate is on', () => {
  const reading = { level: 41.7, gate_open: true, gate_gain: 1, threshold: 30 }
  assert.deepEqual(nativeMeterReading(reading, true, { stale: true }), {
    level: 0,
    gateOpen: false,
    gated: true,
    threshold: 30
  })
})

// ---- pictures and streams' sounds ---------------------------------------------------------------

// A call that receives pictures: the node's router has video, and its sinks answer with a
// picture's RTP parameters for the sources named in `pictures` and an Opus sink's for the rest.
function videoSetup(t, { fake = {}, pictures = ['9:6', '9:8'], video = true } = {}) {
  const s = setup(t, { fake })
  s.node.router = VIDEO_ROUTER
  let mid = 20
  s.node.sinkRtp = (source, sink) =>
    pictures.includes(source)
      ? videoRtp({ mid: String(mid++), ssrc: 7000 + sink, rtxSsrc: 8000 + sink })
      : audioRtp({ mid: String(mid++), ssrc: 9000 + sink })
  s.told.streams = []
  s.told.opened = []
  const hooks = {
    ...s.hooks,
    onStreamSinkFailed: (body) => s.told.streams.push(body),
    onVideoSinkOpened: (body) => s.told.opened.push(body)
  }
  const start = (options = {}) => s.start({ video, hooks, ...options })
  return { ...s, start }
}

const receiveShare = (call, { sourceId = '9:6', streamKey = 'share-1', ...rest } = {}) =>
  call.receiveVideo({ sourceId, clientId: PEER, kind: 'stream', streamKey, ...rest })

test('a call that can show pictures opens with video where the hello hands them out, and without where not', async (t) => {
  const able = videoSetup(t)
  const call = await able.start().result
  await able.rig.waitReceived((m) => 'open_voice' in m)
  assert.equal(wire(able.rig).find((m) => 'open_voice' in m).open_voice.video, true)
  assert.equal(call.video.surfaces, true)
  call.close()

  for (const video of [
    null,
    { decode: [{ codec: 'H264', hardware: true, software: true }], surfaces: false }
  ]) {
    const unable = videoSetup(t, { fake: { video } })
    const voiceOnly = await unable.start().result
    assert.equal(wire(unable.rig).find((m) => 'open_voice' in m).open_voice.video, false)
    assert.equal(voiceOnly.video, null)
    assert.equal(voiceOnly.live, true, 'the voice stays native')
    voiceOnly.close()
  }

  // A window that cannot show the pictures never asks for them.
  const hidden = videoSetup(t, { video: false })
  const plain = await hidden.start().result
  assert.equal(wire(hidden.rig).find((m) => 'open_voice' in m).open_voice.video, false)
  assert.equal(plain.video, null)
  plain.close()
})

test('a picture: CreateSink on the receive transport, then add_video_sink, left paused for its view role', async (t) => {
  const s = videoSetup(t)
  const call = await s.start().result
  let named = null
  const sink = await receiveShare(call, { onSink: (node) => (named = node) })
  assert.equal(sink.node, 40)
  assert.equal(named, 40)
  assert.deepEqual(s.node.named('createSink')[0].args, ['t2', '9:6'])
  assert.equal(s.node.named('resumeSink').length, 0, 'its view role resumes it, not the call')
  await s.rig.waitReceived((m) => 'add_video_sink' in m)
  const added = wire(s.rig).find((m) => 'add_video_sink' in m).add_video_sink
  assert.deepEqual(added, {
    sink: 40,
    client: PEER,
    kind: 'stream',
    stream_key: 'share-1',
    rtp_parameters: sink.rtp_parameters
  })
  const webcam = await call.receiveVideo({ sourceId: '9:8', clientId: PEER, kind: 'webcam' })
  await s.rig.waitReceived((m) => m.add_video_sink?.sink === webcam.node)
  const cam = wire(s.rig).find((m) => m.add_video_sink?.sink === webcam.node).add_video_sink
  assert.equal(cam.kind, 'webcam')
  assert.ok(!('stream_key' in cam))
  await until(() => s.told.opened.length === 2, 'video_sink_opened for both')
  assert.deepEqual(s.told.opened.map((body) => body.sink).sort(), [40, webcam.node])
  assert.deepEqual(s.rig.protocolErrors, [])
  assert.deepEqual(s.told.failures, [])
  call.close()
})

test("a stream's sound: add_sink of its kind with its stream key and the sharer's volume, before the resume", async (t) => {
  const s = videoSetup(t)
  const call = await s.start().result
  const sink = await call.receiveStreamAudio({
    sourceId: '9:7',
    clientId: PEER,
    streamKey: 'share-1',
    gain: 1.4,
    muted: true
  })
  assert.ok(
    s.timeline.indexOf('write:add_sink') < s.timeline.indexOf('node:resumeSink'),
    'add_sink is written before ConfigureSink resumes the sink'
  )
  await s.rig.waitReceived((m) => 'add_sink' in m)
  const added = wire(s.rig).find((m) => 'add_sink' in m).add_sink
  assert.deepEqual(added, {
    sink: sink.node,
    client: PEER,
    kind: 'stream_audio',
    stream_key: 'share-1',
    rtp_parameters: sink.rtp_parameters,
    gain: 1.4,
    muted: true
  })
  assert.equal(await call.setSinkAudio({ sink: sink.node, gain: 0.5, muted: false }), true)
  assert.equal(await call.setStreamBus({ gain: 0.25, ramp_ms: 120 }), true)
  await s.rig.waitReceived((m) => 'set_stream_bus' in m)
  assert.deepEqual(wire(s.rig).find((m) => 'set_sink_audio' in m).set_sink_audio, {
    sink: sink.node,
    gain: 0.5,
    muted: false
  })
  assert.deepEqual(wire(s.rig).find((m) => 'set_stream_bus' in m).set_stream_bus, {
    gain: 0.25,
    ramp_ms: 120
  })
  await s.rig.flush()
  assert.deepEqual(s.rig.protocolErrors, [])
  call.close()
})

test("a refused picture or stream's sound is that stream's failure, never the call's, however often", async (t) => {
  const s = videoSetup(t, { fake: { add_video_sink: 'refuse', add_sink: 'refuse' } })
  const call = await s.start().result
  const outcomes = []
  for (const sourceId of ['9:6', '9:8']) {
    const kind = sourceId === '9:6' ? 'stream' : 'webcam'
    await call
      .receiveVideo({ sourceId, clientId: PEER, kind, streamKey: kind === 'stream' ? 'k' : null })
      .then(
        () => outcomes.push('received'),
        (err) => outcomes.push(err.nativeRefused ? 'refused' : err.message)
      )
  }
  await call.receiveStreamAudio({ sourceId: '9:7', clientId: PEER, streamKey: 'k' }).then(
    () => outcomes.push('received'),
    (err) => outcomes.push(err.nativeRefused ? 'refused' : err.message)
  )
  // Each refusal is told once: by the receive call while it waits, or as onStreamSinkFailed.
  await until(
    () => outcomes.filter((o) => o === 'refused').length + s.told.streams.length === 3,
    'every refusal told'
  )
  for (const told of s.told.streams) assert.equal(told.reason, 'refused')
  assert.ok(outcomes.every((o) => o === 'refused' || o === 'received'))
  assert.deepEqual(s.told.failures, [])
  assert.equal(call.live, true)
  // A refused sink is not removed (nothing was added), and the call leaves closing it at the node
  // to the one it told: releasing each told sink closes exactly those three there.
  await s.rig.flush()
  assert.ok(!wire(s.rig).some((m) => 'remove_sink' in m))
  assert.deepEqual(s.node.named('closeNode'), [])
  for (const told of s.told.streams) call.releaseSink(told.sink, { closeSink: true })
  assert.deepEqual(
    s.node
      .named('closeNode')
      .map((c) => c.args[0])
      .sort(),
    s.told.streams.map((told) => told.sink).sort()
  )
  assert.equal(new Set(s.told.streams.map((told) => told.sink)).size, 3, 'three different sinks')
  assert.ok(!wire(s.rig).some((m) => 'remove_sink' in m))
  call.close()
})

test('video_sink_failed is told with its reason; the sink is then removed and closed at the node', async (t) => {
  const s = videoSetup(t)
  const call = await s.start().result
  const sink = await receiveShare(call)
  await until(() => s.told.opened.length === 1, 'video_sink_opened')
  s.rig.control({ fail_video_sink: { sink: sink.node, reason: 'decoder' } })
  await until(() => s.told.streams.length === 1, 'the failure told')
  assert.deepEqual(
    { ...s.told.streams[0], message: typeof s.told.streams[0].message },
    { sink: sink.node, sourceId: '9:6', reason: 'decoder', message: 'string' }
  )
  call.releaseSink(sink.node, { closeSink: true })
  await s.rig.waitReceived((m) => m.remove_sink?.sink === sink.node)
  assert.deepEqual(
    s.node.named('closeNode').map((c) => c.args[0]),
    [sink.node]
  )
  assert.deepEqual(s.told.failures, [])
  await s.rig.flush()
  assert.deepEqual(s.rig.protocolErrors, [])
  call.close()
})

// The one failure path (createNativeStreamFailures) on the real call: each held source's sink,
// released at the node and in the process; what is received again; what tiles say they failed.
// `partnerOf` here is every other held source, whatever its stream key: which sources soup/index.js
// pairs as a share's two halves is not exercised.
function streamModel(call, fallback) {
  const held = new Map()
  const record = { received: [], shownFailed: [] }
  const failures = createNativeStreamFailures({
    fallback,
    release: (id) => {
      const sink = held.get(id)
      if (sink == null) return
      held.delete(id)
      call.releaseSink(sink, { closeSink: true })
    },
    receive: (id) => record.received.push(id),
    showFailed: (id) => record.shownFailed.push(id),
    partnerOf: (id) => [...held.keys()].filter((other) => other !== id),
    keyOf: () => 'share-1',
    log: { warn: () => {}, log: () => {} }
  })
  return { held, record, failures }
}

for (const fallback of [true, false]) {
  test(`a picture that fails in the process, fallback ${fallback ? 'on' : 'off'}: every other held source is released with it, at the node and in the process`, async (t) => {
    const s = videoSetup(t)
    const call = await s.start().result
    const model = streamModel(call, fallback)
    const picture = await receiveShare(call)
    const sound = await call.receiveStreamAudio({
      sourceId: '9:7',
      clientId: PEER,
      streamKey: 'share-1'
    })
    model.held.set('9:6', picture.node)
    model.held.set('9:7', sound.node)
    // The sink was written to the fake on its input, the failure goes on another channel: a
    // failure that gets there before the sink is added is dropped. The fake says the sink opened
    // once it has it, so the failure waits for that.
    await until(
      () => s.told.opened.some((body) => body.sink === picture.node),
      'video_sink_opened for the picture'
    )
    s.rig.control({ fail_video_sink: { sink: picture.node, reason: 'surfaces' } })
    await until(() => s.told.streams.length === 1, 'the failure told')
    model.failures.failed(s.told.streams[0].sourceId, s.told.streams[0].reason)

    await s.rig.waitReceived((m) => m.remove_sink?.sink === sound.node)
    await s.rig.waitReceived((m) => m.remove_sink?.sink === picture.node)
    assert.deepEqual(
      s.node
        .named('closeNode')
        .map((c) => c.args[0])
        .sort(),
      [picture.node, sound.node].sort()
    )
    if (fallback) {
      assert.deepEqual(model.record.received, ['9:6', '9:7'])
      assert.deepEqual(model.record.shownFailed, [])
      assert.equal(model.failures.keptOff('share-1'), true, 'the stream stays with Chromium')
    } else {
      assert.deepEqual(model.record.received, [])
      assert.deepEqual(model.record.shownFailed, ['9:6', '9:7'])
      assert.equal(model.failures.keptOff('share-1'), false, 'watching again tries natively')
    }
    assert.deepEqual(s.told.failures, [], 'the call goes on')
    assert.equal(call.live, true)
    call.close()
  })

  test(`the process going, fallback ${fallback ? 'on' : 'off'}: every source handed to callGone moves to Chromium or fails`, async (t) => {
    const s = videoSetup(t)
    const call = await s.start().result
    const model = streamModel(call, fallback)
    const picture = await receiveShare(call)
    const webcam = await call.receiveVideo({ sourceId: '9:8', clientId: PEER, kind: 'webcam' })
    model.held.set('9:6', picture.node)
    model.held.set('9:8', webcam.node)
    s.rig.control({ exit: 1 })
    await until(() => s.told.failures.length === 1, 'the call failure')
    // soup forgets its sinks without a word (the receive transport takes them at the node).
    const ids = [...model.held.keys()]
    model.held.clear()
    model.failures.callGone(ids, s.told.failures[0])
    if (fallback) {
      assert.deepEqual(model.record.received, ['9:6', '9:8'])
      assert.deepEqual(model.record.shownFailed, [])
    } else {
      assert.deepEqual(model.record.received, [])
      assert.deepEqual(model.record.shownFailed, ['9:6', '9:8'])
    }
    call.close()
  })
}

test("a picture's sink still being made when the call fails rejects marked as the call's, not the stream's", async (t) => {
  const s = videoSetup(t)
  const call = await s.start().result
  // CreateSink answers only once the call has failed.
  let answer
  const answered = new Promise((resolve) => (answer = resolve))
  const createSink = s.node.createSink
  s.node.createSink = async (...args) => {
    await answered
    return createSink(...args)
  }
  const receiving = receiveShare(call).then(
    () => null,
    (err) => err
  )
  await turn(10)
  s.rig.control({ exit: 1 })
  await until(() => s.told.failures.length === 1, 'the call failure')
  answer()
  const err = await receiving
  assert.ok(err, 'it rejects')
  assert.equal(err.callUnusable, true)
  assert.equal(err.sourceGone, false)
  assert.ok(!err.nativeRefused)
  assert.equal(call.failed, s.told.failures[0])
  // A sink asked for after the failure is refused at once, marked the same way.
  const late = await receiveShare(call, { sourceId: '9:8' }).then(
    () => null,
    (e) => e
  )
  assert.equal(late?.callUnusable, true)
  assert.match(late.message, /not live/)
  call.close()
})
