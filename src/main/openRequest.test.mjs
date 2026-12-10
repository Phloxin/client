import test from 'node:test'
import assert from 'node:assert/strict'
import { openBody, openCodec, setCodecBody } from './openRequest.js'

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
