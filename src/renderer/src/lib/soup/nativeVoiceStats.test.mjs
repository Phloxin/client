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
  nativeSinkStats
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
