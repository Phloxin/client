// The renderer's calls for received pictures and a stream's sound (nativeVoice.js), through
// main's voice host and the fake voice sidecar as a real process. The fake sends no pictures: what
// these establish is the requests as written, the messages that reach the caller, and the
// refusals, not anything about a picture.
//   node --test src/renderer/src/lib/soup/nativeVoiceVideo.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { callParams, createVoiceRig, previewParams } from '../../../../main/fakeVoiceHarness.mjs'
import {
  askState,
  audioRtp,
  videoCallParams,
  videoRtp
} from '../../../../main/fakeVoiceVideoFixtures.mjs'
import {
  addSinkBody,
  addVideoSinkBody,
  createNativeVoice,
  openVoiceBody,
  refusalOf,
  setSinkAudioBody,
  setStreamBusBody
} from './nativeVoice.js'

const SNOWFLAKE = '1204998712233918464'
const turn = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))

const DEFAULT_TIMEOUT_MS = 15_000
// Disable premature stats-stall firing under heavy CPU load in tests that do not check stalls.
const IDLE_STATS_STALL_MS = 60_000

// Resolves once `predicate` holds; fails saying what did not happen after `timeoutMs`.
async function until(predicate, what, timeoutMs = DEFAULT_TIMEOUT_MS) {
  const deadline = performance.now() + timeoutMs
  while (!predicate()) {
    if (performance.now() >= deadline) throw new Error(`timed out waiting for ${what}`)
    await turn(5)
  }
}

function rigFor(t, options = {}) {
  const rig = createVoiceRig({
    ...options,
    voice: { statsStallMs: IDLE_STATS_STALL_MS, ...options.voice }
  })
  t.after(() => rig.cleanup())
  return rig
}

function next(session, name, timeoutMs = DEFAULT_TIMEOUT_MS) {
  return new Promise((resolve, reject) => {
    const off = session.on(name, (body) => {
      clearTimeout(timer)
      off()
      resolve(body)
    })
    const timer = setTimeout(() => {
      off()
      reject(new Error(`no ${name} in time`))
    }, timeoutMs)
  })
}

// The next `stats` that `predicate` holds for within `timeoutMs`.
async function statsWhere(session, predicate, timeoutMs = DEFAULT_TIMEOUT_MS) {
  const deadline = performance.now() + timeoutMs
  for (;;) {
    const remaining = deadline - performance.now()
    if (remaining <= 0) throw new Error('no such stats came')
    const body = await next(session, 'stats', remaining)
    if (predicate(body)) return body
  }
}

const wire = (rig) => rig.received.filter((message) => !('hello' in message))
const withoutTime = (body) => {
  const { t_ms: time, ...rest } = body
  assert.equal(typeof time, 'number')
  return rest
}

async function openVideoCall(t, fake = {}) {
  const rig = rigFor(t, { fake: { stats_ms: 40, mic_level_ms: 0, ...fake } })
  const session = await rig.voice.openCall(videoCallParams())
  return { rig, session }
}

test('open_voice carries video as the protocol words it, and a call must say it', async (t) => {
  const rig = rigFor(t)
  const session = await rig.voice.openCall(videoCallParams())
  assert.equal(wire(rig)[0].open_voice.video, true)
  assert.deepEqual(rig.protocolErrors, [])
  await session.close()

  const plain = rigFor(t)
  await plain.voice.openCall(callParams())
  assert.equal(wire(plain)[0].open_voice.video, false)
  assert.equal(openVoiceBody(callParams({ video: false })).video, false)
  assert.throws(() => openVoiceBody(callParams({ video: 'yes' })), {
    message: 'open_voice: video is not a boolean'
  })
  const unsaid = callParams()
  delete unsaid.video
  assert.throws(() => openVoiceBody(unsaid), { message: 'open_voice: video is not a boolean' })
})

test("the video option decides open_voice's video from the hello, keeping the voice where no picture can be handed out", async (t) => {
  const seen = []
  const decide = (hello) => {
    seen.push(hello.video)
    return hello.video?.surfaces === true
  }
  const able = rigFor(t)
  await able.voice.openCall(videoCallParams({ video: false }), { video: decide })
  assert.equal(wire(able)[0].open_voice.video, true)
  assert.equal(seen[0].surfaces, true)

  for (const video of [
    null,
    { decode: [{ codec: 'H264', hardware: true, software: true }], surfaces: false }
  ]) {
    const unable = rigFor(t, { fake: { video } })
    const session = await unable.voice.openCall(videoCallParams(), { video: decide })
    assert.equal(wire(unable)[0].open_voice.video, false)
    assert.equal(session.state, 'open')
    assert.deepEqual(unable.protocolErrors, [])
  }
  await assert.rejects(rigFor(t).voice.openPreview(previewParams(), { video: decide }), {
    message: /the video option is a function of the hello, for a call/
  })
})

test("hello's video is on the session's hello, and null without it", async (t) => {
  const rig = rigFor(t)
  const session = await rig.voice.openCall(videoCallParams())
  assert.equal(session.hello.video.surfaces, true)
  assert.deepEqual(
    session.hello.video.decode.map((entry) => entry.codec),
    ['H264', 'H264High', 'VP9', 'AV1']
  )
  assert.deepEqual(session.hello.video.decode[0], { codec: 'H264', hardware: true, software: true })

  const bare = rigFor(t, { fake: { video: null } })
  const without = await bare.voice.openCall(callParams())
  assert.equal(without.hello.video, null)
})

test('a call with video is not opened on a sidecar that cannot make surfaces', async (t) => {
  for (const [label, video] of [
    ['has no video', null],
    [
      'has no surfaces',
      { decode: [{ codec: 'H264', hardware: true, software: true }], surfaces: false }
    ]
  ]) {
    const rig = rigFor(t, { fake: { video } })
    await assert.rejects(rig.voice.openCall(videoCallParams()), (err) => {
      assert.match(err.message, /does not take video/, label)
      return true
    })
    assert.equal(rig.host.live().length, 0, label)
    // open_voice was never written (the process was only closed).
    assert.ok(!wire(rig).some((message) => 'open_voice' in message), label)
  }
})

test('add_video_sink is written as the protocol words it and answered by video_sink_opened', async (t) => {
  const { rig, session } = await openVideoCall(t)
  const opened = next(session, 'video_sink_opened')
  const rtp = videoRtp({ scalabilityMode: 'L1T3' })
  assert.equal(
    await session.addVideoSink({
      sink: 57,
      client: BigInt(SNOWFLAKE),
      kind: 'stream',
      stream_key: 'stream-key-1',
      rtp_parameters: rtp
    }),
    true
  )
  assert.deepEqual(withoutTime(await opened), {
    sink: 57,
    codec: 'AV1',
    decoder: 'av1 (vaapi)',
    hardware: true
  })
  assert.deepEqual(wire(rig).at(-1), {
    add_video_sink: {
      sink: 57,
      client: SNOWFLAKE,
      kind: 'stream',
      stream_key: 'stream-key-1',
      rtp_parameters: rtp
    }
  })
  assert.deepEqual(rig.protocolErrors, [])
})

test('a webcam has no stream key; the codec and decoder follow the request and the fake', async (t) => {
  const { rig, session } = await openVideoCall(t)
  const first = next(session, 'video_sink_opened')
  await session.addVideoSink({
    sink: 61,
    client: SNOWFLAKE,
    kind: 'webcam',
    rtp_parameters: videoRtp({
      mime: 'video/H264',
      parameters: { 'packetization-mode': 1, 'profile-level-id': '640c1f' },
      mid: '8',
      ssrc: 11,
      rtxSsrc: 12
    })
  })
  const high = withoutTime(await first)
  assert.deepEqual(high, { sink: 61, codec: 'H264High', decoder: 'h264 (vaapi)', hardware: true })
  assert.ok(!('stream_key' in wire(rig).at(-1).add_video_sink))

  // Spatial layers of VP9 are decoded in software, whatever the GPU lists.
  const second = next(session, 'video_sink_opened')
  await session.addVideoSink({
    sink: 62,
    client: SNOWFLAKE,
    kind: 'webcam',
    rtp_parameters: videoRtp({
      mime: 'video/VP9',
      scalabilityMode: 'L3T3_KEY',
      mid: '9',
      ssrc: 21,
      rtxSsrc: 22
    })
  })
  assert.deepEqual(withoutTime(await second), {
    sink: 62,
    codec: 'VP9',
    decoder: 'vp9',
    hardware: false
  })
  assert.deepEqual(rig.protocolErrors, [])
})

test('software decoding is what the fake is told to use, and a takeover is told again', async (t) => {
  const { session, rig } = await openVideoCall(t, { video_decoder: 'software' })
  const heard = []
  session.on('video_sink_opened', (body) => heard.push(withoutTime(body)))
  await session.addVideoSink({
    sink: 57,
    client: SNOWFLAKE,
    kind: 'stream',
    stream_key: 'k',
    rtp_parameters: videoRtp()
  })
  await until(() => heard.length > 0, 'video_sink_opened')
  assert.deepEqual(heard, [{ sink: 57, codec: 'AV1', decoder: 'libdav1d', hardware: false }])
  rig.control({ video_software: 57 })
  await until(() => heard.length === 2, 'video_sink_opened again after the takeover')
})

test('video_sink_failed reaches the caller once per sink with each reason the protocol names', async (t) => {
  const { rig, session } = await openVideoCall(t)
  const failures = []
  session.on('video_sink_failed', (body) => failures.push(withoutTime(body)))
  const opened = new Set()
  session.on('video_sink_opened', (body) => opened.add(body.sink))
  const reasons = ['decoder', 'stream', 'surfaces', 'internal']
  for (const [index, reason] of reasons.entries()) {
    await session.addVideoSink({
      sink: 70 + index,
      client: SNOWFLAKE,
      kind: 'stream',
      stream_key: `k${index}`,
      rtp_parameters: videoRtp({ mid: String(20 + index), ssrc: 100 + index, rtxSsrc: 200 + index })
    })
    // The request goes to the fake on its input, the control on another channel: a control that
    // gets there before its sink is added is dropped. The fake says the sink opened once it has
    // it, so the control waits for that.
    await until(() => opened.has(70 + index), `sink ${70 + index} to be opened by the fake`)
    rig.control({ fail_video_sink: { sink: 70 + index, reason, message: `broke ${reason}` } })
  }
  // A second failure of the same sink is not sent.
  rig.control({ fail_video_sink: { sink: 70, reason: 'internal' } })
  await until(() => failures.length >= reasons.length, 'all video_sink_failed events')
  // Confirm the sidecar processed the duplicate control message, flush its stdin, and wait for a
  // marker written afterwards on the FIFO stdout stream before asserting no duplicate arrived.
  await askState(rig)
  await rig.flush()
  const barrier = next(session, 'remote_talking')
  rig.control({ emit: { remote_talking: { client: SNOWFLAKE, talking: true } } })
  await barrier
  assert.deepEqual(failures, [
    { sink: 70, reason: 'decoder', message: 'broke decoder' },
    { sink: 71, reason: 'stream', message: 'broke stream' },
    { sink: 72, reason: 'surfaces', message: 'broke surfaces' },
    { sink: 73, reason: 'internal', message: 'broke internal' }
  ])
  assert.equal(session.state, 'open', 'a failed sink is not a failure of the call')
  assert.equal(session.failure, null)
  const stats = await statsWhere(session, (body) =>
    body.receive?.video_sinks?.every((row) => row.failed !== false)
  )
  assert.deepEqual(
    stats.receive.video_sinks.map((row) => row.failed),
    reasons
  )
})

test('a fake told to fail every video sink fails it instead of opening it', async (t) => {
  const { session } = await openVideoCall(t, { video_sink_failed: 'surfaces' })
  const events = []
  session.on('video_sink_opened', () => events.push('opened'))
  session.on('video_sink_failed', (body) => events.push(body.reason))
  await session.addVideoSink({
    sink: 5,
    client: SNOWFLAKE,
    kind: 'stream',
    stream_key: 'k',
    rtp_parameters: videoRtp()
  })
  await until(() => events.length > 0, 'video_sink_failed')
  // The fake's stats row says whether the sink was ever opened.
  const stats = await statsWhere(
    session,
    (body) => body.receive?.video_sinks?.[0]?.failed === 'surfaces'
  )
  assert.equal(stats.receive.video_sinks[0].decoder, null, 'the fake opened the sink')
  assert.deepEqual(events, ['surfaces'])
})

test("a stream's sound is added with its kind and stream key; a microphone with its kind alone", async (t) => {
  const { rig, session } = await openVideoCall(t)
  assert.equal(
    await session.addSink({
      sink: 58,
      client: SNOWFLAKE,
      kind: 'stream_audio',
      stream_key: 'stream-key-1',
      rtp_parameters: audioRtp({ mid: '7', ssrc: 1180227315 }),
      gain: 0.8,
      muted: false
    }),
    true
  )
  assert.equal(
    await session.addSink({
      sink: 41,
      client: SNOWFLAKE,
      kind: 'microphone',
      rtp_parameters: audioRtp()
    }),
    true
  )
  await rig.waitReceived((m) => m.add_sink?.sink === 41)
  const [stream, mic] = wire(rig).filter((m) => 'add_sink' in m)
  assert.deepEqual(stream.add_sink, {
    sink: 58,
    client: SNOWFLAKE,
    kind: 'stream_audio',
    stream_key: 'stream-key-1',
    rtp_parameters: audioRtp({ mid: '7', ssrc: 1180227315 }),
    gain: 0.8,
    muted: false
  })
  assert.deepEqual(mic.add_sink, {
    sink: 41,
    client: SNOWFLAKE,
    kind: 'microphone',
    rtp_parameters: audioRtp()
  })
  assert.deepEqual(rig.protocolErrors, [])
  const state = await askState(rig)
  assert.deepEqual(
    state.sinks.map((sink) => [sink.sink, sink.kind, sink.stream_key]),
    [
      [58, 'stream_audio', 'stream-key-1'],
      [41, 'microphone', null]
    ]
  )
})

test('set_sink_audio and set_stream_bus are written as worded and the fake records them', async (t) => {
  const { rig, session } = await openVideoCall(t)
  await session.addSink({
    sink: 58,
    client: SNOWFLAKE,
    kind: 'stream_audio',
    stream_key: 'k',
    rtp_parameters: audioRtp({ mid: '7', ssrc: 2 })
  })
  assert.equal(await session.setSinkAudio({ sink: 58, gain: 0.5, muted: true }), true)
  assert.equal(await session.setSinkAudio({ sink: 58, gain: 1.5 }), true)
  assert.equal(await session.setStreamBus({ gain: 0.3, ramp_ms: 150 }), true)
  assert.equal(await session.setStreamBus({ gain: 1, ramp_ms: 0 }), true)
  await rig.waitReceived((m) => m.set_stream_bus?.ramp_ms === 0)
  assert.deepEqual(
    wire(rig)
      .slice(-4)
      .map((m) => m),
    [
      { set_sink_audio: { sink: 58, gain: 0.5, muted: true } },
      { set_sink_audio: { sink: 58, gain: 1.5 } },
      { set_stream_bus: { gain: 0.3, ramp_ms: 150 } },
      { set_stream_bus: { gain: 1, ramp_ms: 0 } }
    ]
  )
  assert.deepEqual(rig.protocolErrors, [])
  const state = await askState(rig)
  assert.deepEqual(state.stream_bus, { gain: 1, ramp_ms: 0 })
  const sink = state.sinks.find((entry) => entry.sink === 58)
  assert.equal(sink.gain, 1.5)
  assert.equal(sink.muted, true, 'an absent muted leaves it as it was')
})

test('the bodies of the new requests refuse what does not fit, before anything is written', async (t) => {
  const { rig, session } = await openVideoCall(t)
  const before = rig.received.length
  const rtp = audioRtp()
  const cases = [
    [
      () => session.addSink({ sink: 1, client: '1', kind: 'sound', rtp_parameters: rtp }),
      'add_sink: kind is not microphone or stream_audio'
    ],
    [
      () => session.addSink({ sink: 1, client: '1', kind: 'stream_audio', rtp_parameters: rtp }),
      'add_sink: stream_key is not a string'
    ],
    [
      () =>
        session.addSink({
          sink: 1,
          client: '1',
          kind: 'microphone',
          stream_key: 'k',
          rtp_parameters: rtp
        }),
      'add_sink: stream_key is only for kind stream_audio'
    ],
    [
      () => session.addVideoSink({ sink: 1, client: '1', rtp_parameters: rtp }),
      'add_video_sink: kind is not webcam or stream'
    ],
    [
      () => session.addVideoSink({ sink: 1, client: '1', kind: 'stream', rtp_parameters: rtp }),
      'add_video_sink: stream_key is not a string'
    ],
    [
      () =>
        session.addVideoSink({
          sink: 1,
          client: '1',
          kind: 'webcam',
          stream_key: 'k',
          rtp_parameters: rtp
        }),
      'add_video_sink: stream_key is only for kind stream'
    ],
    [
      () => session.addVideoSink({ sink: 0, client: '1', kind: 'webcam', rtp_parameters: rtp }),
      'add_video_sink: sink is not an integer from 1 to 4294967295'
    ],
    [
      () => session.addVideoSink({ sink: 1, client: 12.5, kind: 'webcam', rtp_parameters: rtp }),
      'add_video_sink: client is not a client id'
    ],
    [
      () => session.setSinkAudio({ sink: 1, gain: 2.5 }),
      'set_sink_audio: gain is not a number from 0 to 2'
    ],
    [
      () => session.setSinkAudio({ sink: 1.5 }),
      'set_sink_audio: sink is not an integer from 1 to 4294967295'
    ],
    [
      () => session.setSinkAudio({ sink: 1, muted: 'no' }),
      'set_sink_audio: muted is not a boolean'
    ],
    [
      () => session.setStreamBus({ gain: 1.1, ramp_ms: 10 }),
      'set_stream_bus: gain is not a number from 0 to 1'
    ],
    [
      () => session.setStreamBus({ gain: 1 }),
      'set_stream_bus: ramp_ms is not a number from 0 to 10000'
    ],
    [
      () => session.setStreamBus({ gain: 1, ramp_ms: 10001 }),
      'set_stream_bus: ramp_ms is not a number from 0 to 10000'
    ]
  ]
  for (const [call, message] of cases) await assert.rejects(call(), { message })
  // Whatever was written has been read once the fake is flushed.
  await rig.flush()
  assert.equal(rig.received.length, before, 'a refused request was written')
  // Every caller says the kind: a sink without one is refused, not taken as a microphone.
  assert.throws(() => addSinkBody({ sink: 1, client: '1', rtp_parameters: {}, stream_key: null }), {
    message: 'add_sink: kind is not microphone or stream_audio'
  })
  assert.equal(
    addSinkBody({ sink: 1, client: '1', kind: 'microphone', rtp_parameters: {}, stream_key: null })
      .kind,
    'microphone'
  )
  assert.ok(addVideoSinkBody({ sink: 1, client: '1', kind: 'webcam', rtp_parameters: {} }))
  assert.ok(setSinkAudioBody({ sink: 1 }))
  assert.ok(setStreamBusBody({ gain: 0, ramp_ms: 10000 }))
})

test('remove_sink takes a sink of either kind; one that is not added is an error with its sink', async (t) => {
  const { rig, session } = await openVideoCall(t)
  await session.addVideoSink({
    sink: 57,
    client: SNOWFLAKE,
    kind: 'stream',
    stream_key: 'k',
    rtp_parameters: videoRtp()
  })
  await session.addSink({
    sink: 58,
    client: SNOWFLAKE,
    kind: 'stream_audio',
    stream_key: 'k',
    rtp_parameters: audioRtp({ mid: '7', ssrc: 2 })
  })
  const errors = []
  session.on('error', (body) => errors.push(withoutTime(body)))
  assert.equal(await session.removeSink(57), true)
  assert.equal(await session.removeSink(58), true)
  assert.equal(await session.removeSink(57), true)
  await until(() => errors.length > 0, 'the refusal of the second remove_sink')
  assert.deepEqual(errors, [
    { message: 'remove_sink: sink 57 is not added', fatal: false, sink: 57 }
  ])
  assert.deepEqual((await askState(rig)).sinks, [])
})

test('refusals of the new requests are the existing non-fatal error, matched by the request name', async (t) => {
  const { rig, session } = await openVideoCall(t)
  const errors = []
  session.on('error', (body) => errors.push(body))
  await session.addVideoSink({
    sink: 90,
    client: SNOWFLAKE,
    kind: 'webcam',
    rtp_parameters: videoRtp({ mime: 'video/VP8' })
  })
  await session.setSinkAudio({ sink: 91, gain: 1 })
  await until(() => errors.length === 2, 'both refusals')
  await rig.flush()
  assert.equal(errors[0].message, 'add_video_sink: VP8 is not received here')
  assert.equal(errors[0].sink, 90)
  assert.equal(refusalOf(errors[0].message, 'add_video_sink'), true)
  assert.equal(errors[1].message, 'set_sink_audio: sink 91 is not added')
  assert.ok(errors.every((body) => body.fatal === false))
  assert.equal(session.state, 'open')
  assert.deepEqual(rig.protocolErrors.length, 2)
})

test('a call that asked for no video is refused add_video_sink, and its stream audio still plays', async (t) => {
  const rig = rigFor(t, { fake: { stats_ms: 0, mic_level_ms: 0 } })
  const session = await rig.voice.openCall(callParams())
  const errors = []
  session.on('error', (body) => errors.push(body.message))
  await session.addVideoSink({
    sink: 57,
    client: SNOWFLAKE,
    kind: 'stream',
    stream_key: 'k',
    rtp_parameters: videoRtp()
  })
  await session.addSink({
    sink: 58,
    client: SNOWFLAKE,
    kind: 'stream_audio',
    stream_key: 'k',
    rtp_parameters: audioRtp()
  })
  await until(() => errors.length > 0, 'the refusal of add_video_sink')
  // The fake tells every refusal it sends: once it is flushed, a refusal of add_sink would be here.
  await rig.flush()
  assert.deepEqual(rig.protocolErrors, ['add_video_sink: this call receives no video'])
  assert.deepEqual(errors, ['add_video_sink: this call receives no video'])
})

test("status passes main's video through, and null when main has none", async () => {
  const video = { decode: [{ codec: 'H264', hardware: true, software: false }], surfaces: true }
  const bridge = (status) => ({ status: async () => status })
  const given = createNativeVoice({ bridge: () => bridge({ enabled: true, video }) })
  assert.deepEqual((await given.status()).video, video)
  const none = createNativeVoice({ bridge: () => bridge({ enabled: true }) })
  assert.equal((await none.status()).video, null)
})
