import test from 'node:test'
import assert from 'node:assert/strict'
import {
  openAudio,
  openBody,
  openCodec,
  setCodecBody,
  sidecarArgs,
  testAudioMode
} from './openRequest.js'

// What the renderer sends (nativeShare.js), with a made-up key.
const params = (video) => ({
  router_rtp_capabilities: { codecs: [] },
  transport: { id: 't1', ice_parameters: {}, ice_candidates: [], dtls_parameters: {}, extra: 1 },
  e2ee: {
    format: 1,
    epoch: 2,
    key: 'a2V5',
    kid: 3,
    counter: 4,
    source: { tag: 'screen', stream_key: '1:7:abc' }
  },
  video
})
const SOURCE = { pattern: { width: 1920, height: 1080, fps: 60 } }

test('openBody passes degrade on when it is size or rate (fix C1)', () => {
  for (const degrade of ['size', 'rate']) {
    const body = openBody(
      params({ start_bitrate: 8_000_000, max_bitrate: 20_000_000, codec: 'H264', degrade }),
      SOURCE
    )
    assert.deepEqual(body.video, {
      start_bitrate: 8_000_000,
      max_bitrate: 20_000_000,
      codec: 'H264',
      degrade
    })
  }
})

test('openBody leaves any other degrade out, so the sidecar takes its default', () => {
  for (const degrade of [undefined, null, '', 'Size', 'motion', 1, {}]) {
    const body = openBody(params({ start_bitrate: 1, max_bitrate: 2, degrade }), SOURCE)
    assert.deepEqual(
      body.video,
      { start_bitrate: 1, max_bitrate: 2, codec: 'H264' },
      String(degrade)
    )
    assert.equal('degrade' in body.video, false)
  }
})

test("openBody keeps only the protocol's fields", () => {
  const body = openBody(
    params({ start_bitrate: 1, max_bitrate: 2, codec: 'AV1', degrade: 'size', other: 'x' }),
    SOURCE
  )
  assert.deepEqual(Object.keys(body), [
    'router_rtp_capabilities',
    'transport',
    'e2ee',
    'source',
    'video'
  ])
  assert.deepEqual(body.transport, {
    id: 't1',
    ice_parameters: {},
    ice_candidates: [],
    dtls_parameters: {}
  })
  assert.deepEqual(body.e2ee.source, { tag: 'screen', stream_key: '1:7:abc' })
  assert.deepEqual(body.source, SOURCE)
  assert.deepEqual(body.video, { start_bitrate: 1, max_bitrate: 2, codec: 'AV1', degrade: 'size' })
})

test('openBody refuses no e2ee and a codec other than H264High, H264 or AV1', () => {
  assert.throws(() => openBody({ video: {} }, SOURCE), /no e2ee/)
  for (const codec of ['VP9', 'h264high', 'H264HIGH', 'Av1']) {
    assert.throws(() => openBody(params({ codec }), SOURCE), /not H264High, H264 or AV1/, codec)
  }
})

test('openBody passes H264High on', () => {
  const body = openBody(params({ start_bitrate: 1, max_bitrate: 2, codec: 'H264High' }), SOURCE)
  assert.deepEqual(body.video, { start_bitrate: 1, max_bitrate: 2, codec: 'H264High' })
})

test('openCodec: the codec asked for when the sidecar lists it', () => {
  assert.equal(openCodec(params({ codec: 'H264High' }), ['H264', 'H264High']), 'H264High')
  assert.equal(openCodec(params({}), ['H264']), 'H264')
  // Not listed: none, the open fails.
  assert.equal(openCodec(params({ codec: 'H264High' }), ['H264']), null)
  assert.equal(openCodec(params({ codec: 'AV1' }), null), null)
})

test('openCodec: with the ordered list, the first the sidecar lists', () => {
  const codecs = ['AV1', 'H264High', 'H264']
  assert.equal(openCodec(params({ codecs }), ['H264', 'H264High', 'AV1']), 'AV1')
  assert.equal(openCodec(params({ codecs }), ['H264', 'H264High']), 'H264High')
  // An older sidecar without High opens H264, as an Automatic share did before High.
  assert.equal(openCodec(params({ codecs: ['H264High', 'H264'] }), ['H264']), 'H264')
  assert.equal(openCodec(params({ codecs: ['H264High'] }), ['H264']), null)
  // The list wins over a codec beside it.
  assert.equal(openCodec(params({ codec: 'AV1', codecs: ['H264'] }), ['H264', 'AV1']), 'H264')
})

test('openCodec and openBody refuse a list with a codec open does not take, or an empty one', () => {
  for (const codecs of [[], ['VP9'], ['H264', 'h264high'], ['H264', null]]) {
    assert.throws(() => openCodec(params({ codecs }), ['H264']), /not H264High, H264 or AV1/)
    assert.throws(() => openBody(params({ codecs }), SOURCE), /not H264High, H264 or AV1/)
  }
})

test('openBody sends the codec chosen from the list, never the list', () => {
  const asked = params({ start_bitrate: 1, max_bitrate: 2, codecs: ['H264High', 'H264'] })
  // Before the hello: the first one asked for.
  assert.deepEqual(openBody(asked, SOURCE).video, {
    start_bitrate: 1,
    max_bitrate: 2,
    codec: 'H264High'
  })
  // After it: the sidecar's choice.
  assert.deepEqual(openBody(asked, SOURCE, 'H264').video, {
    start_bitrate: 1,
    max_bitrate: 2,
    codec: 'H264'
  })
  assert.throws(() => openBody(asked, SOURCE, 'AV1'), /not asked for/)
})

test('setCodecBody takes the codecs open takes', () => {
  assert.deepEqual(setCodecBody('H264'), { codec: 'H264' })
  assert.deepEqual(setCodecBody('H264High'), { codec: 'H264High' })
  assert.deepEqual(setCodecBody('AV1'), { codec: 'AV1' })
  for (const codec of ['VP9', 'Av1', 'h264', undefined]) {
    assert.throws(() => setCodecBody(codec), /not H264High, H264 or AV1/, String(codec))
  }
})

// What a share that wants sound sends (nativeShare.js), and a sidecar's hello.audio_backends.
const withAudio = (audio) => ({ ...params({ start_bitrate: 1, max_bitrate: 2 }), audio })
const PIPEWIRE = ['pipewire']
const WASAPI = ['wasapi-process-loopback']

test('openAudio passes each capture mode on to a sidecar that captures sound', () => {
  for (const backends of [PIPEWIRE, WASAPI]) {
    assert.deepEqual(openAudio(withAudio({ mode: 'system' }), { backends }), { mode: 'system' })
    assert.deepEqual(
      openAudio(withAudio({ mode: 'app', targets: ['window:1311922:0'] }), { backends }),
      { mode: 'app', targets: ['window:1311922:0'] }
    )
    // Linux: the playback apps' process ids, as the picker lists them.
    assert.deepEqual(
      openAudio(withAudio({ mode: 'app', targets: ['4210', '4388'] }), { backends }),
      { mode: 'app', targets: ['4210', '4388'] }
    )
  }
})

test("openAudio: system-exclude-self leaves out main's process, whatever the renderer said", () => {
  assert.deepEqual(
    openAudio(withAudio({ mode: 'system-exclude-self', exclude_pid: 1 }), {
      backends: PIPEWIRE,
      excludePid: 4210
    }),
    { mode: 'system-exclude-self', exclude_pid: 4210 }
  )
  // Only that mode carries it.
  assert.deepEqual(
    openAudio(withAudio({ mode: 'system', exclude_pid: 1 }), {
      backends: PIPEWIRE,
      excludePid: 4210
    }),
    { mode: 'system' }
  )
})

test('openAudio keeps targets for app only, and only the fields the protocol has', () => {
  const body = openAudio(withAudio({ mode: 'system', targets: ['x'], other: 1, exclude_pid: 3 }), {
    backends: PIPEWIRE,
    excludePid: 9
  })
  assert.deepEqual(body, { mode: 'system' })
})

test('openAudio passes bitrate and ptime_ms only when set and in range', () => {
  const open = (fields) =>
    openAudio(withAudio({ mode: 'system', ...fields }), { backends: PIPEWIRE })
  assert.deepEqual(open({}), { mode: 'system' })
  assert.deepEqual(open({ bitrate: 128_000, ptime_ms: 10 }), {
    mode: 'system',
    bitrate: 128_000,
    ptime_ms: 10
  })
  assert.deepEqual(open({ bitrate: 16_000, ptime_ms: 20 }), {
    mode: 'system',
    bitrate: 16_000,
    ptime_ms: 20
  })
  for (const fields of [
    { bitrate: 15_999 },
    { bitrate: 510_001 },
    { bitrate: 128_000.5 },
    { bitrate: '128000' },
    { ptime_ms: 40 },
    { ptime_ms: '20' },
    { ptime_ms: null }
  ]) {
    assert.deepEqual(open(fields), { mode: 'system' }, JSON.stringify(fields))
  }
})

test('openAudio: no sound asked for, none sent', () => {
  for (const audio of [undefined, null]) {
    assert.equal(openAudio(withAudio(audio), { backends: PIPEWIRE }), null)
    assert.equal(openAudio(withAudio(audio)), null)
  }
})

test('openAudio sends no capture mode to a sidecar whose hello lists no audio backend', () => {
  for (const mode of ['system', 'system-exclude-self']) {
    for (const backends of [[], null, 'pipewire', {}]) {
      assert.equal(openAudio(withAudio({ mode }), { backends }), null, `${mode} ${backends}`)
    }
  }
  assert.equal(openAudio(withAudio({ mode: 'app', targets: ['1'] }), { backends: [] }), null)
})

test('openAudio before the hello only checks the request', () => {
  assert.deepEqual(openAudio(withAudio({ mode: 'system' })), { mode: 'system' })
  assert.throws(() => openAudio(withAudio({ mode: 'everything' })), /audio mode/)
})

test('openAudio refuses a mode the protocol does not have, and the test tone without the hook', () => {
  for (const mode of ['tone', 'system-legacy', 'none', 'stub', 'System', '', undefined, 1]) {
    assert.throws(
      () => openAudio(withAudio({ mode }), { backends: PIPEWIRE }),
      /audio mode is not app, system or system-exclude-self/,
      String(mode)
    )
  }
  for (const audio of ['system', 1, true]) {
    assert.throws(() => openAudio(withAudio(audio), { backends: PIPEWIRE }), /not an object/)
  }
})

test('openAudio takes the test tone with the hook, even from a sidecar that captures no sound', () => {
  for (const backends of [PIPEWIRE, [], undefined]) {
    assert.deepEqual(openAudio(withAudio({ mode: 'tone' }), { allowTone: true, backends }), {
      mode: 'tone'
    })
  }
  // The capture modes still need a backend with the hook on.
  assert.equal(openAudio(withAudio({ mode: 'system' }), { allowTone: true, backends: [] }), null)
})

test('openAudio refuses app audio without a list of targets', () => {
  for (const targets of [
    undefined,
    null,
    [],
    'window:1:0',
    [''],
    [1],
    [null],
    ['ok', ''],
    ['x'.repeat(257)],
    Array.from({ length: 65 }, (_, i) => String(i))
  ]) {
    assert.throws(
      () => openAudio(withAudio({ mode: 'app', targets }), { backends: PIPEWIRE }),
      /app audio targets/,
      JSON.stringify(targets)
    )
  }
  assert.deepEqual(
    openAudio(withAudio({ mode: 'app', targets: ['x'.repeat(256)] }), { backends: PIPEWIRE })
      .targets[0].length,
    256
  )
})

test('openBody sends audio after video when there is some, and nothing for it otherwise', () => {
  const asked = withAudio({ mode: 'system' })
  const audio = openAudio(asked, { backends: PIPEWIRE })
  const body = openBody(asked, SOURCE, 'H264', audio)
  assert.deepEqual(Object.keys(body), [
    'router_rtp_capabilities',
    'transport',
    'e2ee',
    'source',
    'video',
    'audio'
  ])
  assert.deepEqual(body.audio, { mode: 'system' })
  for (const none of [null, undefined]) {
    assert.equal('audio' in openBody(asked, SOURCE, 'H264', none), false)
  }
})

test('the test tone is on only with PYLON_NATIVE_SHARE_AUDIO=tone under the harness', () => {
  assert.equal(testAudioMode({ env: 'tone', harness: true }), 'tone')
  assert.equal(testAudioMode({ env: ' tone ', harness: true }), 'tone')
  // Without PYLON_TEST=1 the variable means nothing.
  for (const harness of [false, undefined, 'true', 1]) {
    assert.equal(testAudioMode({ env: 'tone', harness }), null, String(harness))
  }
  for (const env of [undefined, '', 'Tone', 'TONE', 'system', 'tone:1']) {
    assert.equal(testAudioMode({ env, harness: true }), null, String(env))
  }
})

test('the sidecar gets --test-hooks only for the test tone', () => {
  assert.deepEqual(sidecarArgs('tone'), ['--test-hooks'])
  for (const testAudio of [null, undefined, 'system', '']) {
    assert.deepEqual(sidecarArgs(testAudio), [], String(testAudio))
  }
  assert.deepEqual(sidecarArgs(testAudioMode({ env: 'tone', harness: false })), [])
  assert.deepEqual(sidecarArgs(testAudioMode({ env: 'tone', harness: true })), ['--test-hooks'])
})
