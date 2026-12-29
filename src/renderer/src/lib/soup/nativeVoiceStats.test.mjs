// The native voice process's stats in the shapes the app's readers take, and the "no audio" check
// of a remote microphone it plays (nativeVoiceStats.js).
//   node --test src/renderer/src/lib/soup/nativeVoiceStats.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  NATIVE_HEALTH_STRIKES,
  decryptDropTotal,
  evaluateNativeSinkHealth,
  nativeConnectionSample,
  nativeConsumerStats,
  nativeMicMetrics,
  nativeProducerStats,
  nativeRecvAudioMetrics,
  nativeRecvVideoMetrics,
  nativeSinkStats,
  nativeVideoSinkRow,
  nativeVideoSinkStats
} from './nativeVoiceStats.js'

const PEER = '1204998712233918464'
const NO_DROPS = { no_key: 0, auth: 0, replay: 0, no_trailer: 0, malformed: 0 }

const sinkStats = (overrides = {}) => ({
  sink: 41,
  client: PEER,
  packets: 598,
  bytes: 71811,
  loss_fraction: 0,
  nacks: 0,
  decrypt_drops: { ...NO_DROPS },
  lost: 1,
  fec_recovered: 1,
  concealed_ms: 20,
  delay_ms: 42,
  target_delay_ms: 40,
  jitter_ms: 3.1,
  underruns: 0,
  ...overrides
})

const MIC = {
  opus: 'speech',
  muted: false,
  ms_since_open: 11950,
  dtls_version: 'DTLS1_2',
  paused: false,
  frames_encoded: 597,
  frames_sent: 402,
  dtx_frames_sent: 6,
  voice_frames_sent: 390,
  frames_skipped_dtx: 195,
  frames_dropped_capture: 0,
  frames_dropped_stale: 1,
  frames_dropped_encryption: 0,
  packets_sent: 402,
  bytes_sent: 61230,
  bitrate_bps: 41120,
  encoder_bitrate_bps: 96000,
  loss_fraction: 0.02,
  packets_lost: 3,
  jitter_ms: 1.2,
  rtt_ms: 18.4,
  capture_delay_ms_median: 21.3,
  encode_ms_median: 0.21
}

const statsWith = (sinks, mic = MIC) => ({
  ms_since_open: 12004,
  mic,
  receive: { ms_since_open: 11960, dtls_version: 'DTLS1_2', sinks },
  speaker: { lead_ms: 10.7, underruns: 0 }
})

test("a sink's stats are found by its node and its drops summed", () => {
  const stats = statsWith([sinkStats(), sinkStats({ sink: 42 })])
  assert.equal(nativeSinkStats(stats, 42).sink, 42)
  assert.equal(nativeSinkStats(stats, 43), null)
  assert.equal(nativeSinkStats({ receive: null }, 41), null)
  assert.equal(nativeSinkStats(null, 41), null)
  assert.equal(decryptDropTotal({ ...NO_DROPS, no_key: 3, auth: 2 }), 5)
  assert.equal(decryptDropTotal(undefined), 0)
})

test("a remote microphone's numbers in the debug panel's receive shape", () => {
  const first = nativeRecvAudioMetrics(sinkStats(), 1000, undefined, 10.7)
  assert.equal(first.metrics.recvKbps, null, 'no rate without a previous sample')
  assert.equal(first.metrics.native, true)
  assert.equal(first.metrics.packetsReceived, 598)
  assert.equal(first.metrics.packetsLost, 1)
  assert.equal(first.metrics.jitterMs, 3.1)
  assert.equal(first.metrics.jitterBufferMs, 42)
  assert.equal(first.metrics.playoutMs, 10.7)
  assert.equal(first.metrics.decryptDrops, 0)
  assert.equal(first.metrics.audioLevel, null)
  const second = nativeRecvAudioMetrics(
    sinkStats({ bytes: 71811 + 12000, concealed_ms: 30 }),
    2000,
    first.snapshot,
    10.7
  )
  assert.equal(second.metrics.recvKbps, 96, '12000 bytes over a second')
  assert.equal(second.metrics.concealedSamplesDelta, 480, '10 ms at 48 kHz')
  // A sink with no stats yet keeps the previous sample.
  assert.deepEqual(nativeRecvAudioMetrics(null, 3000, second.snapshot), {
    metrics: {},
    snapshot: second.snapshot
  })
})

test("our microphone's numbers in the debug panel's send shape", () => {
  const metrics = nativeMicMetrics(MIC)
  assert.equal(metrics.native, true)
  assert.equal(metrics.sendKbps, 41.12)
  assert.equal(metrics.packetsSent, 402)
  assert.equal(metrics.targetBitrate, 96000)
  assert.equal(metrics.rttMs, 18.4)
  assert.equal(metrics.jitterMs, 1.2)
  assert.equal(metrics.packetsLost, 3)
  assert.equal(metrics.fractionLost, 0.02)
  assert.equal(metrics.silenceFramesSent, 6, 'the DTX packets')
  assert.equal(metrics.framesDropped, 1)
  assert.equal(metrics.captureDelayMs, 21.3)
  assert.deepEqual(nativeMicMetrics(null), { native: true, implementation: 'Pylon native engine' })
})

test("the connection indicator's sample: the mic's round trip and loss, the sinks' loss", () => {
  const first = nativeConnectionSample(statsWith([sinkStats({ packets: 100, lost: 0 })]), null)
  assert.deepEqual(first.metrics, { rttMs: 18.4, inboundLoss: null, outboundLoss: 0.02 })
  const second = nativeConnectionSample(
    statsWith([sinkStats({ packets: 148, lost: 2 }), sinkStats({ sink: 42, packets: 0, lost: 0 })]),
    first.snapshot
  )
  assert.equal(second.metrics.inboundLoss, 2 / 50)
  // A sink going shrinks the sums: no data, not a negative loss.
  const third = nativeConnectionSample(
    statsWith([sinkStats({ sink: 42, packets: 10, lost: 0 })]),
    second.snapshot
  )
  assert.equal(third.metrics.inboundLoss, null)
  // Before the transports connected the process has no mic or receive numbers.
  assert.deepEqual(nativeConnectionSample({ mic: null, receive: null }, null), {
    metrics: { rttMs: null, inboundLoss: null, outboundLoss: null },
    snapshot: null
  })
})

test("the e2e hooks' consumer and producer of the native call", () => {
  const entry = { consumerId: '41', clientId: PEER, sinkNode: 41 }
  const consumer = nativeConsumerStats(
    entry,
    sinkStats({ decrypt_drops: { ...NO_DROPS, no_key: 2 } })
  )
  assert.equal(consumer.kind, 'audio')
  assert.equal(consumer.owner, PEER)
  assert.equal(consumer.native, true)
  assert.equal(consumer.packetsReceived, 598)
  assert.equal(consumer.packetsLost, 1)
  assert.equal(consumer.bytesReceived, 71811)
  assert.equal(consumer.decryptDrops.no_key, 2)
  assert.equal(consumer.framesDecoded, null)
  assert.equal(nativeConsumerStats(entry, null).missing, 'sink stats')

  const producer = nativeProducerStats('100', MIC)
  assert.equal(producer.producerId, '100')
  assert.equal(producer.produced, 'Audio')
  assert.equal(producer.paused, false)
  assert.equal(producer.packetsSent, 402)
  assert.equal(producer.framesEncoded, 597)
  assert.equal(nativeProducerStats('100', { ...MIC, muted: true }).paused, true)
  assert.equal(nativeProducerStats('100', null).missing, 'mic stats')
})

// A video sink's row as PROTOCOL.md's example gives it.
const videoRow = (overrides = {}) => ({
  sink: 57,
  client: PEER,
  kind: 'stream',
  stream_key: 'key-1',
  codec: 'AV1',
  decoder: 'av1 (vaapi)',
  hardware: true,
  failed: false,
  width: 1920,
  height: 1080,
  packets: 52811,
  bytes: 61022310,
  bitrate_bps: 5120334,
  packets_lost: 4,
  loss_fraction: 0.01,
  nacks: 2,
  plis: 1,
  key_frames: 1,
  decrypt_drops: { ...NO_DROPS, auth: 3 },
  frames_received: 598,
  frames_decoded: 597,
  frames_presented: 596,
  frames_dropped: { incomplete: 1, behind: 2, decode: 3, late: 4, no_surface: 5 },
  received_fps: 60,
  decoded_fps: 59.5,
  presented_fps: 59,
  jitter_ms: 4.2,
  buffer_delay_ms: 21.7,
  decode_ms_median: 2.1,
  decode_ms_max: 3.8,
  sync_offset_ms: 3,
  surfaces_held: 2,
  ...overrides
})

test("a video sink's row is found by its node, and every field of it is read", () => {
  const stats = {
    ...statsWith([]),
    receive: {
      ms_since_open: 1,
      dtls_version: 'DTLS1_2',
      sinks: [],
      video_sinks: [videoRow(), videoRow({ sink: 61 })]
    }
  }
  assert.equal(nativeVideoSinkStats(stats, 61).sink, 61)
  assert.equal(nativeVideoSinkStats(stats, 99), null)
  assert.equal(nativeVideoSinkStats(statsWith([]), 57), null, 'a process with no video_sinks')
  assert.equal(nativeVideoSinkStats({ receive: null }, 57), null)
  assert.deepEqual(nativeVideoSinkRow(nativeVideoSinkStats(stats, 57)), {
    sink: 57,
    client: PEER,
    kind: 'stream',
    streamKey: 'key-1',
    codec: 'AV1',
    decoder: 'av1 (vaapi)',
    hardware: true,
    failed: false,
    width: 1920,
    height: 1080,
    packets: 52811,
    bytes: 61022310,
    bitrateBps: 5120334,
    packetsLost: 4,
    lossFraction: 0.01,
    nacks: 2,
    plis: 1,
    keyFrames: 1,
    decryptDrops: { ...NO_DROPS, auth: 3 },
    framesReceived: 598,
    framesDecoded: 597,
    framesPresented: 596,
    framesDropped: { incomplete: 1, behind: 2, decode: 3, late: 4, no_surface: 5 },
    receivedFps: 60,
    decodedFps: 59.5,
    presentedFps: 59,
    jitterMs: 4.2,
    bufferDelayMs: 21.7,
    decodeMsMedian: 2.1,
    decodeMsMax: 3.8,
    syncOffsetMs: 3,
    surfacesHeld: 2
  })
})

test('a video sink before its first picture and one that failed are read as they come', () => {
  const before = nativeVideoSinkRow(
    videoRow({
      decoder: null,
      hardware: null,
      width: null,
      height: null,
      loss_fraction: null,
      buffer_delay_ms: null,
      decode_ms_median: null,
      decode_ms_max: null,
      sync_offset_ms: null,
      stream_key: null,
      kind: 'webcam'
    })
  )
  assert.equal(before.decoder, null)
  assert.equal(before.hardware, null)
  assert.equal(before.width, null)
  assert.equal(before.lossFraction, null)
  assert.equal(before.bufferDelayMs, null)
  assert.equal(before.decodeMsMax, null)
  assert.equal(before.syncOffsetMs, null)
  assert.equal(before.streamKey, null)
  assert.equal(nativeVideoSinkRow(videoRow({ failed: 'decoder' })).failed, 'decoder')
  // A row with fields missing gives nulls, and 0 for a drop counter, not an exception.
  const bare = nativeVideoSinkRow({ sink: 1 })
  assert.equal(bare.packets, null)
  assert.deepEqual(bare.framesDropped, {
    incomplete: 0,
    behind: 0,
    decode: 0,
    late: 0,
    no_surface: 0
  })
  assert.deepEqual(bare.decryptDrops, {})
  assert.equal(bare.failed, null)
})

test("a video sink's numbers in the debug panel's receive shape", () => {
  const { metrics, snapshot } = nativeRecvVideoMetrics(videoRow())
  assert.equal(snapshot, null)
  assert.equal(metrics.native, true)
  assert.equal(metrics.recvKbps, 5120.334)
  assert.equal(metrics.fps, 59)
  assert.equal(metrics.width, 1920)
  assert.equal(metrics.height, 1080)
  assert.equal(metrics.framesDecoded, 597)
  assert.equal(metrics.framesDropped, 15, 'every reason summed')
  assert.equal(metrics.keyFramesDecoded, 1)
  assert.equal(metrics.pliCount, 1)
  assert.equal(metrics.nackCount, 2)
  assert.equal(metrics.packetsLost, 4)
  assert.equal(metrics.jitterMs, 4.2)
  assert.equal(metrics.jitterBufferMs, 21.7)
  assert.equal(metrics.decoderImplementation, 'av1 (vaapi)')
  assert.equal(metrics.hardware, true)
  assert.equal(metrics.decryptDrops, 3)
  assert.equal(metrics.freezeCount, null)
  assert.equal(metrics.frameJitterMs, null)
  assert.equal(metrics.syncOffsetMs, 3)
  assert.equal(metrics.surfacesHeld, 2)
  assert.deepEqual(metrics.framesDroppedByReason, {
    incomplete: 1,
    behind: 2,
    decode: 3,
    late: 4,
    no_surface: 5
  })
  assert.deepEqual(nativeRecvVideoMetrics(null), { metrics: {}, snapshot: null })
})

test("a stream's sound is read as a microphone is, with its key, kind and the hold for its picture", () => {
  const sound = sinkStats({
    sink: 58,
    kind: 'stream_audio',
    stream_key: 'key-1',
    sync_hold_ms: 85.5
  })
  const { metrics } = nativeRecvAudioMetrics(sound, 1000, undefined, 10.7)
  assert.equal(metrics.sinkKind, 'stream_audio')
  assert.equal(metrics.streamKey, 'key-1')
  assert.equal(metrics.syncHoldMs, 85.5)
  assert.equal(metrics.jitterBufferMs, 42)
  const mic = nativeRecvAudioMetrics(
    sinkStats({ kind: 'microphone', stream_key: null, sync_hold_ms: null }),
    1000
  )
  assert.equal(mic.metrics.syncHoldMs, null)
  assert.equal(mic.metrics.streamKey, null)
  const consumer = nativeConsumerStats({ consumerId: '58', clientId: PEER, sinkNode: 58 }, sound)
  assert.equal(consumer.sinkKind, 'stream_audio')
  assert.equal(consumer.streamKey, 'key-1')
  assert.equal(consumer.syncHoldMs, 85.5)
  assert.equal(consumer.kind, 'audio')
})

test("the e2e hooks' consumer of a video sink", () => {
  const entry = { consumerId: '57', clientId: PEER, sinkNode: 57, kind: 'video' }
  const consumer = nativeConsumerStats(entry, videoRow())
  assert.equal(consumer.kind, 'video')
  assert.equal(consumer.sinkKind, 'stream')
  assert.equal(consumer.owner, PEER)
  assert.equal(consumer.native, true)
  assert.equal(consumer.framesDecoded, 597)
  assert.equal(consumer.keyFramesDecoded, 1)
  assert.equal(consumer.pliCount, 1)
  assert.equal(consumer.frameWidth, 1920)
  assert.equal(consumer.frameHeight, 1080)
  assert.equal(consumer.packetsReceived, 52811)
  assert.equal(consumer.bytesReceived, 61022310)
  assert.equal(consumer.packetsLost, 4)
  assert.equal(consumer.decryptDrops.auth, 3)
  assert.equal(consumer.framesPresented, 596)
  assert.equal(consumer.surfacesHeld, 2)
  assert.equal(nativeConsumerStats(entry, null).missing, 'sink stats')
})

// One window's sample of a sink.
const sample = (packets, { drops = 0, delayMs = 40, expectsAudio = true } = {}) => ({
  packets,
  decryptDrops: drops,
  delayMs,
  expectsAudio
})

test('no packets while the owner speaks, in two windows in a row, makes the sink again', () => {
  const health = {}
  assert.equal(evaluateNativeSinkHealth(health, sample(100)), null, 'the baseline')
  assert.equal(evaluateNativeSinkHealth(health, sample(100)), null, 'one bad window')
  assert.match(evaluateNativeSinkHealth(health, sample(100)), /no packets/)

  // A good window in between starts the count again.
  const mended = {}
  evaluateNativeSinkHealth(mended, sample(100))
  evaluateNativeSinkHealth(mended, sample(100))
  evaluateNativeSinkHealth(mended, sample(150))
  assert.equal(evaluateNativeSinkHealth(mended, sample(150)), null)
  assert.equal(NATIVE_HEALTH_STRIKES, 2)
})

test('silence, a muted owner and our deafen never count as no audio', () => {
  const health = {}
  evaluateNativeSinkHealth(health, sample(100, { expectsAudio: false }))
  for (let i = 0; i < 5; i++) {
    assert.equal(evaluateNativeSinkHealth(health, sample(100, { expectsAudio: false })), null)
  }
  // The owner starts speaking: the window that began silent does not count.
  assert.equal(evaluateNativeSinkHealth(health, sample(100, { expectsAudio: true })), null)
  assert.equal(evaluateNativeSinkHealth(health, sample(160, { expectsAudio: true })), null)
})

test('decrypt drops that keep growing, or a buffer past a second, make the sink again', () => {
  const drops = {}
  evaluateNativeSinkHealth(drops, sample(100, { drops: 3 }))
  assert.equal(evaluateNativeSinkHealth(drops, sample(150, { drops: 5 })), null)
  assert.match(evaluateNativeSinkHealth(drops, sample(200, { drops: 9 })), /decrypt drops/)

  // Drops that stopped growing (a join's routine no_key) do not.
  const routine = {}
  evaluateNativeSinkHealth(routine, sample(100, { drops: 0 }))
  evaluateNativeSinkHealth(routine, sample(150, { drops: 3 }))
  assert.equal(evaluateNativeSinkHealth(routine, sample(200, { drops: 3 })), null)
  assert.equal(evaluateNativeSinkHealth(routine, sample(250, { drops: 3 })), null)

  const bloated = {}
  evaluateNativeSinkHealth(bloated, sample(100, { delayMs: 1500 }))
  assert.equal(evaluateNativeSinkHealth(bloated, sample(150, { delayMs: 1500 })), null)
  assert.match(evaluateNativeSinkHealth(bloated, sample(200, { delayMs: 1200 })), /buffer delay/)
  // No delay figure: no strike.
  const unknown = {}
  evaluateNativeSinkHealth(unknown, sample(100, { delayMs: null }))
  assert.equal(evaluateNativeSinkHealth(unknown, sample(150, { delayMs: null })), null)
  assert.equal(evaluateNativeSinkHealth(unknown, sample(200, { delayMs: null })), null)
})

test('a late figure left over from the last frame played never counts once the owner is silent', () => {
  // One late burst, then silence or a mute: the delay stays the last frame's, no packets come.
  const silent = {}
  evaluateNativeSinkHealth(silent, sample(100, { delayMs: 1150, expectsAudio: false }))
  for (let i = 0; i < 4; i++) {
    assert.equal(
      evaluateNativeSinkHealth(silent, sample(100, { delayMs: 1150, expectsAudio: false })),
      null
    )
  }
  // A window without a figure breaks the row of late windows.
  const broken = {}
  evaluateNativeSinkHealth(broken, sample(100, { delayMs: 1500 }))
  assert.equal(evaluateNativeSinkHealth(broken, sample(150, { delayMs: 1500 })), null)
  assert.equal(evaluateNativeSinkHealth(broken, sample(200, { delayMs: null })), null)
  assert.equal(evaluateNativeSinkHealth(broken, sample(250, { delayMs: 1500 })), null)
  assert.match(
    evaluateNativeSinkHealth(broken, sample(300, { delayMs: 1500 })),
    /buffer delay 1500/
  )
})
