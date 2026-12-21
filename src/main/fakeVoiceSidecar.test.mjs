// The fake voice sidecar's own answers for video and a stream's sound (fakeVoiceSidecar.mjs):
// every refusal PROTOCOL.md names for them that a fake can tell, written raw through main's voice
// host so that nothing the renderer's bodies would catch first is caught. The fake sends no
// pictures, so nothing here says anything about one.
//   node --test src/main/fakeVoiceSidecar.test.mjs
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import test from 'node:test'

import { openVoiceBody } from '../renderer/src/lib/soup/nativeVoice.js'
import { callParams, createVoiceRig, FAKE_VOICE_SIDECAR } from './fakeVoiceHarness.mjs'
import {
  SPLIT_ID_ROUTER,
  VIDEO_ROUTER,
  askState,
  audioRtp,
  videoCallParams,
  videoRtp
} from './fakeVoiceVideoFixtures.mjs'

const WINDOW = 7
const SNOWFLAKE = '1204998712233918464'

const turn = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))

async function openedRig(t, { fake, params = videoCallParams() } = {}) {
  const rig = createVoiceRig({ fake: { stats_ms: 0, mic_level_ms: 0, ...fake } })
  t.after(() => rig.cleanup())
  const session = await rig.voice.openCall(params)
  return { rig, session, pid: session.pid }
}

// Writes the request as it is and resolves with the error the fake answered it with.
async function refused(rig, pid, name, body) {
  const before = rig.protocolErrors.length
  assert.equal(rig.host.request(WINDOW, pid, name, body), true)
  for (let tries = 0; tries < 100 && rig.protocolErrors.length === before; tries++) await turn(20)
  assert.equal(rig.protocolErrors.length, before + 1, `${name} was not refused`)
  return rig.protocolErrors[before]
}

// Writes the request as it is and checks the fake took it.
async function taken(rig, pid, name, body) {
  const before = rig.protocolErrors.length
  const from = rig.received.length
  assert.equal(rig.host.request(WINDOW, pid, name, body), true)
  await rig.waitReceived((message) => name in message, { from })
  // The fake tells a refusal in a message after the one that says it read the line: wait until
  // it has told everything about the line.
  await rig.flush()
  assert.deepEqual(rig.protocolErrors.slice(before), [], `${name} was refused`)
}

const videoSink = (overrides = {}) => ({
  sink: 57,
  client: SNOWFLAKE,
  kind: 'stream',
  stream_key: 'k',
  rtp_parameters: videoRtp(),
  ...overrides
})
const audioSink = (overrides = {}) => ({
  sink: 58,
  client: SNOWFLAKE,
  kind: 'stream_audio',
  stream_key: 'k',
  rtp_parameters: audioRtp({ mid: '7', ssrc: 2 }),
  ...overrides
})

test('add_video_sink refuses a codec the table does not take, in the words the protocol gives', async (t) => {
  const { rig, pid } = await openedRig(t)
  const rtp = (options) => videoSink({ rtp_parameters: videoRtp(options) })
  assert.equal(
    await refused(rig, pid, 'add_video_sink', rtp({ mime: 'video/VP8' })),
    'add_video_sink: VP8 is not received here'
  )
  assert.equal(
    await refused(rig, pid, 'add_video_sink', rtp({ mime: 'video/H265' })),
    'add_video_sink: H265 is not received here'
  )
  for (const scalabilityMode of ['L2T3', 'L3T3', 'S2T3']) {
    assert.equal(
      await refused(rig, pid, 'add_video_sink', rtp({ scalabilityMode })),
      'add_video_sink: AV1 with spatial layers is not received here',
      scalabilityMode
    )
  }
  // Without packetization-mode 1, another profile of VP9 or AV1, and any other codec.
  for (const options of [
    { mime: 'video/H264', parameters: { 'packetization-mode': 0 } },
    { mime: 'video/H264' },
    { mime: 'video/VP9', parameters: { 'profile-id': 2 } },
    { mime: 'video/AV1', parameters: { profile: 1 } },
    { mime: 'video/flexfec' }
  ]) {
    assert.match(
      await refused(rig, pid, 'add_video_sink', rtp(options)),
      /^add_video_sink: .* is not received here$/,
      options.mime
    )
  }
  assert.deepEqual((await askState(rig)).sinks, [])
})

test('add_video_sink takes what the table takes: single-layer AV1, VP9 with layers, both H264 profiles', async (t) => {
  const { rig, pid } = await openedRig(t)
  let sink = 1
  for (const options of [
    { mime: 'video/AV1', scalabilityMode: 'L1T3' },
    { mime: 'video/AV1' },
    { mime: 'video/VP9', scalabilityMode: 'L3T3_KEY' },
    { mime: 'video/VP9', parameters: { 'profile-id': 0 } },
    { mime: 'video/H264', parameters: { 'packetization-mode': 1, 'profile-level-id': '42e01f' } },
    { mime: 'video/H264', parameters: { 'packetization-mode': 1, 'profile-level-id': '640032' } }
  ]) {
    sink++
    await taken(
      rig,
      pid,
      'add_video_sink',
      videoSink({
        sink,
        rtp_parameters: videoRtp({
          ...options,
          mid: String(sink),
          ssrc: sink * 10,
          rtxSsrc: sink * 10 + 1
        })
      })
    )
  }
  assert.equal((await askState(rig)).sinks.length, 6)
})

test('add_video_sink refuses what the session or the request cannot use', async (t) => {
  const { rig, pid } = await openedRig(t)
  await taken(rig, pid, 'add_video_sink', videoSink())
  await taken(rig, pid, 'add_sink', { ...audioSink(), kind: 'microphone', stream_key: undefined })
  const refusals = [
    [
      'a sink added already, as a video sink',
      videoSink(),
      'add_video_sink: sink 57 is added already'
    ],
    [
      'a sink added already, as an audio sink',
      videoSink({ sink: 58, rtp_parameters: videoRtp({ mid: '1', ssrc: 5, rtxSsrc: 6 }) }),
      'add_video_sink: sink 58 is added already'
    ],
    [
      'a mid another sink has',
      videoSink({ sink: 60, rtp_parameters: videoRtp({ ssrc: 5, rtxSsrc: 6 }) }),
      'add_video_sink: sink 60 has mid 6 already'
    ],
    [
      'an SSRC another sink has',
      videoSink({ sink: 60, rtp_parameters: videoRtp({ mid: '9', rtxSsrc: 6 }) }),
      'add_video_sink: sink 60 has ssrc 2204811763 already'
    ],
    [
      'an RTX SSRC another sink has',
      videoSink({ sink: 60, rtp_parameters: videoRtp({ mid: '9', ssrc: 5 }) }),
      'add_video_sink: sink 60 has ssrc 3119920471 already'
    ],
    [
      'a consumer without RTX',
      videoSink({ sink: 60, rtp_parameters: videoRtp({ mid: '9', ssrc: 5, rtx: false }) }),
      'add_video_sink: consumer has no RTX'
    ],
    [
      'a client that is not a client id',
      videoSink({ sink: 60, client: '12x' }),
      'add_video_sink: client is not a client id'
    ],
    [
      'a kind other than the two',
      videoSink({ sink: 60, kind: 'microphone' }),
      'add_video_sink: kind is not webcam or stream'
    ],
    [
      'a missing stream_key with a stream',
      videoSink({ sink: 60, stream_key: undefined }),
      'add_video_sink: missing field `stream_key`'
    ],
    [
      'a stream_key with a webcam',
      videoSink({ sink: 60, kind: 'webcam' }),
      'add_video_sink: stream_key is only for kind stream'
    ]
  ]
  for (const [label, body, message] of refusals) {
    assert.equal(await refused(rig, pid, 'add_video_sink', body), message, label)
  }
  assert.equal((await askState(rig)).sinks.length, 2, 'nothing a refusal asked for was done')
})

test('add_video_sink is refused for a codec the router did not give, one the hello does not list, and a router with split ids', async (t) => {
  // The router has no AV1.
  const noAv1 = {
    ...VIDEO_ROUTER,
    codecs: VIDEO_ROUTER.codecs.filter((codec) => codec.mimeType !== 'video/AV1')
  }
  const first = await openedRig(t, { params: videoCallParams({ router_rtp_capabilities: noAv1 }) })
  assert.equal(
    await refused(first.rig, first.pid, 'add_video_sink', videoSink()),
    'add_video_sink: consumer payload type 100 is not a video codec the session took from the router'
  )

  const hello = {
    decode: [
      { codec: 'H264', hardware: true, software: false },
      { codec: 'VP9', hardware: true, software: false }
    ],
    surfaces: true
  }
  const second = await openedRig(t, { fake: { video: hello } })
  assert.equal(
    await refused(second.rig, second.pid, 'add_video_sink', videoSink()),
    'add_video_sink: AV1 is not decoded here'
  )
  // VP9 with spatial layers needs a software decoder, which this hello does not list.
  assert.equal(
    await refused(
      second.rig,
      second.pid,
      'add_video_sink',
      videoSink({
        kind: 'webcam',
        stream_key: undefined,
        rtp_parameters: videoRtp({ mime: 'video/VP9', scalabilityMode: 'L3T3_KEY' })
      })
    ),
    'add_video_sink: VP9 is not decoded here'
  )

  // A router that numbers one extension two ways still opens the call, and refuses every picture.
  const third = await openedRig(t, {
    params: videoCallParams({ router_rtp_capabilities: SPLIT_ID_ROUTER })
  })
  assert.match(
    await refused(third.rig, third.pid, 'add_video_sink', videoSink()),
    /^add_video_sink: the router's video extension ids do not fit the session's: /
  )
})

test('add_video_sink, set_sink_audio and set_stream_bus are refused before voice_opened, and a call without video refuses pictures', async (t) => {
  const rig = createVoiceRig({ fake: { stats_ms: 0 } })
  t.after(() => rig.cleanup())
  const { pid } = await rig.host.start(WINDOW, { deliver: () => {} })
  for (const [name, body] of [
    ['add_video_sink', videoSink()],
    ['set_sink_audio', { sink: 58, gain: 1 }],
    ['set_stream_bus', { gain: 1, ramp_ms: 10 }]
  ]) {
    assert.equal(await refused(rig, pid, name, body), `${name} before voice_opened`)
  }

  const plain = await openedRig(t, { params: callParams({ video: false }) })
  assert.equal(
    await refused(plain.rig, plain.pid, 'add_video_sink', videoSink()),
    'add_video_sink: this call receives no video'
  )
})

test("add_sink needs its kind, and a stream key exactly with a stream's sound", async (t) => {
  const { rig, pid } = await openedRig(t)
  const noKind = audioSink()
  delete noKind.kind
  assert.equal(await refused(rig, pid, 'add_sink', noKind), 'add_sink: missing field `kind`')
  assert.equal(
    await refused(rig, pid, 'add_sink', audioSink({ kind: 'webcam' })),
    'add_sink: kind is not microphone or stream_audio'
  )
  assert.equal(
    await refused(rig, pid, 'add_sink', audioSink({ stream_key: undefined })),
    'add_sink: missing field `stream_key`'
  )
  assert.equal(
    await refused(rig, pid, 'add_sink', audioSink({ kind: 'microphone' })),
    'add_sink: stream_key is only for kind stream_audio'
  )
  // A microphone's stream_key may be null.
  await taken(
    rig,
    pid,
    'add_sink',
    audioSink({ sink: 41, kind: 'microphone', stream_key: null, rtp_parameters: audioRtp() })
  )
  // An SSRC another sink has.
  assert.equal(
    await refused(
      rig,
      pid,
      'add_sink',
      audioSink({ sink: 59, rtp_parameters: audioRtp({ mid: '8' }) })
    ),
    'add_sink: sink 59 has ssrc 30419112 already'
  )
  assert.deepEqual(
    (await askState(rig)).sinks.map((sink) => sink.sink),
    [41]
  )
})

test("set_sink_audio is for a stream's sound only; set_stream_bus takes its two fields in range", async (t) => {
  const { rig, pid } = await openedRig(t)
  await taken(rig, pid, 'add_sink', audioSink())
  await taken(
    rig,
    pid,
    'add_sink',
    audioSink({ sink: 41, kind: 'microphone', stream_key: undefined, rtp_parameters: audioRtp() })
  )
  await taken(rig, pid, 'add_video_sink', videoSink())
  assert.equal(
    await refused(rig, pid, 'set_sink_audio', { sink: 99, gain: 1 }),
    'set_sink_audio: sink 99 is not added'
  )
  assert.equal(
    await refused(rig, pid, 'set_sink_audio', { sink: 41, gain: 1 }),
    'set_sink_audio: sink 41 is a microphone'
  )
  assert.equal(
    await refused(rig, pid, 'set_sink_audio', { sink: 57, gain: 1 }),
    'set_sink_audio: sink 57 is a video sink'
  )
  assert.match(
    await refused(rig, pid, 'set_sink_audio', { sink: 58, gain: 2.1 }),
    /^set_sink_audio: gain/
  )
  assert.match(
    await refused(rig, pid, 'set_sink_audio', { sink: 58, muted: 1 }),
    /^set_sink_audio: muted/
  )
  assert.match(
    await refused(rig, pid, 'set_sink_audio', { gain: 1 }),
    /^set_sink_audio: missing field `sink`/
  )
  assert.match(
    await refused(rig, pid, 'set_stream_bus', { ramp_ms: 10 }),
    /^set_stream_bus: missing field `gain`/
  )
  assert.match(
    await refused(rig, pid, 'set_stream_bus', { gain: 1 }),
    /^set_stream_bus: missing field `ramp_ms`/
  )
  assert.match(
    await refused(rig, pid, 'set_stream_bus', { gain: -0.1, ramp_ms: 10 }),
    /^set_stream_bus: gain is out of range/
  )
  assert.match(
    await refused(rig, pid, 'set_stream_bus', { gain: 1, ramp_ms: 10001 }),
    /^set_stream_bus: ramp_ms is out of range/
  )
  const state = await askState(rig)
  assert.equal(state.stream_bus, null, 'nothing a refusal asked for was done')
  assert.equal(state.sinks.find((sink) => sink.sink === 58).gain, 1)
  // set_stream reaches a client's microphones and not its stream's sound.
  await taken(rig, pid, 'set_stream', { client: SNOWFLAKE, gain: 0.25, muted: true })
  const after = await askState(rig)
  assert.equal(after.sinks.find((sink) => sink.sink === 41).gain, 0.25)
  assert.equal(after.sinks.find((sink) => sink.sink === 58).gain, 1)
})

test('open_voice without video is a fatal error, and so is video: true from a sidecar that cannot make surfaces', async (t) => {
  const rig = createVoiceRig({ fake: { stats_ms: 0 } })
  t.after(() => rig.cleanup())
  const events = []
  const { pid } = await rig.host.start(WINDOW, { deliver: (event) => events.push(event) })
  // open_voice as the layer would write it, which always carries video: this one leaves it out.
  const missing = openVoiceBody(videoCallParams())
  delete missing.video
  assert.equal(rig.host.request(WINDOW, pid, 'open_voice', missing), true)
  await rig.waitExit(rig.latest())
  const fatal = events.find((event) => event.name === 'error')
  assert.equal(fatal.body.fatal, true)
  assert.equal(fatal.body.message, 'open_voice: missing field `video`')

  const surfaceless = createVoiceRig({
    fake: { video: { decode: [], surfaces: false }, stats_ms: 0 }
  })
  t.after(() => surfaceless.cleanup())
  const seen = []
  const started = await surfaceless.host.start(WINDOW, { deliver: (event) => seen.push(event) })
  surfaceless.host.request(WINDOW, started.pid, 'open_voice', { ...missing, video: true })
  await surfaceless.waitExit(surfaceless.latest())
  const failed = seen.find((event) => event.name === 'error')
  assert.equal(failed.body.fatal, true)
  assert.equal(failed.body.message, 'open_voice: no picture can be handed out on this machine')

  const videoless = createVoiceRig({ fake: { video: null, stats_ms: 0 } })
  t.after(() => videoless.cleanup())
  const told = []
  const opened = await videoless.host.start(WINDOW, { deliver: (event) => told.push(event) })
  videoless.host.request(WINDOW, opened.pid, 'open_voice', { ...missing, video: true })
  await videoless.waitExit(videoless.latest())
  const refused = told.find((event) => event.name === 'error')
  assert.equal(refused.body.fatal, true)
  assert.equal(refused.body.message, 'open_voice: this sidecar receives no video')
})

test('frame_channel is taken, its name recorded, and a second one replaces the first', async (t) => {
  const rig = createVoiceRig({ fake: { stats_ms: 0, mic_level_ms: 0 } })
  t.after(() => rig.cleanup())
  const session = await rig.voice.openCall(videoCallParams())
  const name = `pylon-frames-${'0123456789abcdef'.repeat(2)}`
  assert.equal(rig.host.connectFrames(WINDOW, session.pid, name), true)
  await rig.waitReceived((message) => 'frame_channel' in message)
  await turn(60)
  assert.deepEqual(rig.protocolErrors, [])
  assert.equal((await askState(rig)).frame_channel, name)
  // A second connect replaces the first.
  const other = `pylon-frames-${'f'.repeat(32)}`
  rig.host.connectFrames(WINDOW, session.pid, other)
  await rig.waitReceived((message) => message.frame_channel?.name === other)
  await turn(60)
  assert.equal((await askState(rig)).frame_channel, other)
  assert.deepEqual(rig.protocolErrors, [])
})

test('frame_channel with a body that is not one name, or a name that is not a name, is refused', async (t) => {
  const { rig, session } = await openedRig(t)
  const child = rig.latest()
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: 'a', other: 1 } })}\n`)
  // A secret is Windows's: on Linux a body other than one name.
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: 'a', secret: 'f'.repeat(32) } })}\n`)
  child.stdin.write(`${JSON.stringify({ frame_channel: {} })}\n`)
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: '' } })}\n`)
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: 'x'.repeat(108) } })}\n`)
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: 'tab\there' } })}\n`)
  for (let tries = 0; tries < 100 && rig.protocolErrors.length < 6; tries++) await turn(20)
  assert.deepEqual(rig.protocolErrors, [
    'frame_channel: the body is {"name": <the host\'s socket name>}',
    'frame_channel: the body is {"name": <the host\'s socket name>}',
    'frame_channel: the body is {"name": <the host\'s socket name>}',
    'frame_channel: not a frame channel name',
    'frame_channel: not a frame channel name',
    'frame_channel: not a frame channel name'
  ])
  assert.equal((await askState(rig)).frame_channel, null)
  assert.equal(session.state, 'open')
})

test('frame_channel playing Windows takes a name and a secret, and refuses one without its secret', async (t) => {
  const { rig } = await openedRig(t, { fake: { platform: 'windows' } })
  const child = rig.latest()
  const pipe = `\\\\.\\pipe\\pylon-frames-${'c'.repeat(32)}`
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: pipe } })}\n`)
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: pipe, secret: 'NOT-HEX' } })}\n`)
  child.stdin.write(`${JSON.stringify({ frame_channel: { name: pipe, secret: '0'.repeat(32) } })}\n`)
  await rig.waitReceived((message) => message.frame_channel?.secret === '0'.repeat(32))
  await turn(60)
  const text = 'frame_channel: the body is {"name": <the window\'s pipe name>, "secret": <32 lowercase hex digits>}'
  assert.deepEqual(rig.protocolErrors, [text, text])
  assert.equal((await askState(rig)).frame_channel, pipe)
})

test('frame_channel is refused when nobody listens on its name, and before hello', async (t) => {
  const refusing = await openedRig(t, { fake: { frame_channel: 'refuse' } })
  const name = `pylon-frames-${'a'.repeat(32)}`
  refusing.rig.host.connectFrames(WINDOW, refusing.pid, name)
  for (let tries = 0; tries < 100 && refusing.rig.protocolErrors.length === 0; tries++)
    await turn(20)
  assert.match(refusing.rig.protocolErrors[0], /^frame_channel: /)
  assert.equal((await askState(refusing.rig)).frame_channel, null)

  const child = spawn(process.execPath, [FAKE_VOICE_SIDECAR], {
    stdio: ['pipe', 'pipe', 'inherit']
  })
  t.after(() => child.kill('SIGKILL'))
  child.stdin.write(`${JSON.stringify({ frame_channel: { name } })}\n`)
  child.stdout.setEncoding('utf8')
  const line = await new Promise((resolve) => child.stdout.once('data', resolve))
  assert.equal(JSON.parse(line).error.message, 'hello must come first')
})

test('a sidecar without video has no frame_channel', async (t) => {
  const { rig, pid } = await openedRig(t, { fake: { video: null }, params: callParams() })
  rig.host.connectFrames(WINDOW, pid, `pylon-frames-${'b'.repeat(32)}`)
  for (let tries = 0; tries < 100 && rig.protocolErrors.length === 0; tries++) await turn(20)
  assert.equal(rig.protocolErrors[0], 'unknown message frame_channel')
})

test('stats lists a row for every audio sink and video sink, with every field the protocol names', async (t) => {
  const rig = createVoiceRig({ fake: { stats_ms: 40, mic_level_ms: 0 } })
  t.after(() => rig.cleanup())
  const session = await rig.voice.openCall(videoCallParams())
  await taken(rig, session.pid, 'add_video_sink', videoSink())
  await taken(rig, session.pid, 'add_sink', audioSink())
  await taken(
    rig,
    session.pid,
    'add_sink',
    audioSink({ sink: 41, kind: 'microphone', stream_key: undefined, rtp_parameters: audioRtp() })
  )
  rig.control({ sink_stats: { sink: 57, frames_presented: 597, width: 1920 } })
  let stats = null
  for (let tries = 0; tries < 40 && !(stats?.receive?.video_sinks?.[0]?.width === 1920); tries++) {
    stats = await new Promise((resolve) => {
      const off = session.on('stats', (body) => {
        off()
        resolve(body)
      })
    })
  }
  const [video] = stats.receive.video_sinks
  assert.deepEqual(
    Object.keys(video).sort(),
    [
      'bitrate_bps',
      'buffer_delay_ms',
      'client',
      'codec',
      'decode_ms_max',
      'decode_ms_median',
      'decoded_fps',
      'decoder',
      'decrypt_drops',
      'failed',
      'frames_decoded',
      'frames_dropped',
      'frames_presented',
      'frames_received',
      'hardware',
      'height',
      'jitter_ms',
      'key_frames',
      'kind',
      'loss_fraction',
      'nacks',
      'packets',
      'packets_lost',
      'plis',
      'presented_fps',
      'received_fps',
      'bytes',
      'stream_key',
      'surfaces_held',
      'sync_offset_ms',
      'sink',
      'width'
    ].sort()
  )
  assert.equal(video.frames_presented, 597, 'a test can move a counter')
  assert.equal(video.kind, 'stream')
  assert.equal(video.stream_key, 'k')
  assert.equal(video.codec, 'AV1')
  assert.equal(video.failed, false)
  assert.deepEqual(
    stats.receive.sinks.map((row) => [row.sink, row.kind, row.stream_key]),
    [
      [58, 'stream_audio', 'k'],
      [41, 'microphone', null]
    ]
  )
  assert.deepEqual(
    Object.keys(stats.receive.sinks[0]).sort(),
    [
      'bytes',
      'client',
      'concealed_ms',
      'decrypt_drops',
      'delay_ms',
      'fec_recovered',
      'jitter_ms',
      'kind',
      'loss_fraction',
      'lost',
      'nacks',
      'packets',
      'sink',
      'stream_key',
      'sync_hold_ms',
      'target_delay_ms',
      'underruns'
    ].sort()
  )
  // A removed sink's row goes, and its overlay with it.
  rig.host.request(WINDOW, session.pid, 'remove_sink', { sink: 57 })
  const after = await new Promise((resolve) => {
    const off = session.on('stats', (body) => {
      if (body.receive.video_sinks.length > 0) return
      off()
      resolve(body)
    })
  })
  assert.equal(after.receive.sinks.length, 2)
})
