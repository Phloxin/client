// The native call's pictures and streams' sounds as the debug panel's rows and the e2e hooks'
// entries (nativeStreamRows.js).
//   node --test src/renderer/src/lib/soup/nativeStreamRows.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { debugInfoRows } from '../streamDebugInfo.js'
import {
  nativeStreamConsumerStats,
  nativeStreamDebugRow,
  nativeStreamSyncEntry
} from './nativeStreamRows.js'

const PEER = '1204998712233918464'
const NO_DROPS = { no_key: 0, auth: 0, replay: 0, no_trailer: 0, malformed: 0 }

const videoSink = (overrides = {}) => ({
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
  bitrate_bps: 5120000,
  packets_lost: 4,
  loss_fraction: 0.01,
  nacks: 2,
  plis: 1,
  key_frames: 1,
  decrypt_drops: { ...NO_DROPS },
  frames_received: 598,
  frames_decoded: 597,
  frames_presented: 596,
  frames_dropped: { incomplete: 0, behind: 2, decode: 0, late: 4, no_surface: 0 },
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

const soundSink = (overrides = {}) => ({
  sink: 58,
  client: PEER,
  kind: 'stream_audio',
  stream_key: 'key-1',
  packets: 1000,
  bytes: 100000,
  loss_fraction: 0,
  nacks: 0,
  decrypt_drops: { ...NO_DROPS },
  lost: 0,
  fec_recovered: 0,
  concealed_ms: 0,
  delay_ms: 80,
  target_delay_ms: 80,
  jitter_ms: 2,
  underruns: 0,
  sync_hold_ms: 35,
  ...overrides
})

const statsWith = ({ sinks = [], video = [], ms = 10000 } = {}) => ({
  receive: { ms_since_open: ms, sinks, video_sinks: video },
  speaker: { lead_ms: 12, underruns: 0 }
})

const pictureEntry = (overrides = {}) => ({
  consumer: {
    rtpParameters: { codecs: [{ mimeType: 'video/AV1', payloadType: 96, clockRate: 90000 }] }
  },
  consumerId: 'c57',
  sinkNode: 57,
  kind: 'video',
  clientId: PEER,
  producedType: 'ScreenShare',
  serverPaused: false,
  viewRole: 'focused',
  decoder: null,
  native: true,
  ...overrides
})

const soundEntry = (overrides = {}) => ({
  consumer: { rtpParameters: { codecs: [{ mimeType: 'audio/opus' }] } },
  consumerId: 'c58',
  sinkNode: 58,
  kind: 'audio',
  clientId: PEER,
  producedType: 'ScreenShareAudio',
  native: true,
  ...overrides
})

const byLabel = (lines) => Object.fromEntries(lines.map((line) => [line.label, line]))

test("a native picture's row has the fields of a Chromium row and the sidecar's numbers", () => {
  const stats = statsWith({ video: [videoSink()], sinks: [soundSink()] })
  const { row, snapshot } = nativeStreamDebugRow('9:6', pictureEntry(), stats, undefined)
  assert.equal(snapshot, null)
  assert.equal(row.key, 'recv:c57')
  assert.equal(row.direction, 'recv')
  assert.equal(row.kind, 'video')
  assert.equal(row.producerId, '9:6')
  assert.equal(row.producedType, 'ScreenShare')
  assert.equal(row.clientId, PEER)
  assert.equal(row.codec, 'AV1')
  assert.equal(row.viewRole, 'focused')
  assert.equal(row.paused, false)
  const m = row.metrics
  assert.equal(m.native, true)
  assert.equal(m.width, 1920)
  assert.equal(m.height, 1080)
  assert.equal(m.fps, 59)
  assert.equal(m.recvKbps, 5120)
  assert.equal(m.decoderImplementation, 'av1 (vaapi)')
  assert.equal(m.hardware, true)
  assert.equal(m.syncOffsetMs, 3)
  assert.equal(m.syncHoldMs, 35, "the hold is its stream's sound's")
  assert.equal(m.framesDropped, 6)
  assert.deepEqual(m.framesDroppedByReason, {
    incomplete: 0,
    behind: 2,
    decode: 0,
    late: 4,
    no_surface: 0
  })
  assert.equal(m.freezeCount, null, 'a number the process does not measure is null')
  assert.equal(m.frameJitterMs, null)
})

test('a picture before its first stats or video_sink_opened has a row with no numbers made up', () => {
  const { row } = nativeStreamDebugRow('9:6', pictureEntry(), null, undefined)
  assert.equal(row.metrics.native, true)
  assert.equal(row.metrics.hardware, null)
  assert.equal(row.metrics.decoderImplementation, undefined)
  assert.equal(row.metrics.syncHoldMs, null)
  const lines = byLabel(debugInfoRows({}, row))
  assert.deepEqual(Object.keys(lines), ['Codec', 'Path'])
})

test("video_sink_opened's word stands in for the decoder until the stats name it", () => {
  const entry = pictureEntry({ decoder: { codec: 'AV1', decoder: 'libdav1d', hardware: false } })
  const stats = statsWith({ video: [videoSink({ decoder: null, hardware: null })] })
  const { row } = nativeStreamDebugRow('9:6', entry, stats, undefined)
  assert.equal(row.metrics.decoderImplementation, 'libdav1d')
  assert.equal(row.metrics.hardware, false)
  // Once the stats say, they win.
  const named = nativeStreamDebugRow('9:6', entry, statsWith({ video: [videoSink()] }), undefined)
  assert.equal(named.row.metrics.decoderImplementation, 'av1 (vaapi)')
  assert.equal(named.row.metrics.hardware, true)
})

test('a webcam has no sound to hold it, so no hold', () => {
  const stats = statsWith({
    video: [videoSink({ kind: 'webcam', stream_key: null, sync_offset_ms: -8 })],
    sinks: [soundSink()]
  })
  const { row } = nativeStreamDebugRow('9:8', pictureEntry(), stats, undefined)
  assert.equal(row.metrics.syncHoldMs, null)
  assert.equal(row.metrics.syncOffsetMs, -8)
})

test("a stream's sound row carries its hold and a rate from the snapshot before", () => {
  const first = nativeStreamDebugRow(
    '9:7',
    soundEntry(),
    statsWith({ sinks: [soundSink({ bytes: 100000 })], ms: 10000 }),
    undefined
  )
  assert.equal(first.row.kind, 'audio')
  assert.equal(first.row.producedType, 'ScreenShareAudio')
  assert.equal(first.row.metrics.native, true)
  assert.equal(first.row.metrics.syncHoldMs, 35)
  assert.equal(first.row.metrics.recvKbps, null, 'no rate without a sample before')
  const second = nativeStreamDebugRow(
    '9:7',
    soundEntry(),
    statsWith({ sinks: [soundSink({ bytes: 110000 })], ms: 11000 }),
    first.snapshot
  )
  assert.equal(second.row.metrics.recvKbps, 80)
  assert.equal(second.row.metrics.playoutMs, 12)
})

test('the overlay of a native picture names the decoder and what only the process knows', () => {
  const stats = statsWith({ video: [videoSink()], sinks: [soundSink()] })
  const { row } = nativeStreamDebugRow('9:6', pictureEntry(), stats, undefined)
  const lines = byLabel(debugInfoRows({}, row))
  assert.equal(lines.Codec.value, 'AV1')
  assert.deepEqual(lines.Codec.chip, { label: 'HW', tone: 'good' })
  assert.equal(lines.Path.value, 'Native')
  assert.equal(lines.Decoder.value, 'av1 (vaapi)')
  assert.equal(lines.Resolution.value, '1920×1080')
  assert.equal(lines.FPS.value, '59')
  assert.equal(lines.Bitrate.value, '5.12 Mbps')
  assert.equal(lines['Jitter buffer'].value, '22 ms')
  assert.equal(lines.Dropped.value, '6 (behind 2, late 4)')
  assert.equal(lines.Dropped.tone, 'warn')
  assert.equal(lines['Packets lost'].value, '4')
  assert.equal(lines['Sync offset'].value, '+3 ms')
  assert.equal(lines['Sync hold'].value, '35 ms')
  assert.equal(lines.Freezes, undefined, 'a number the process does not give is left out')
  assert.equal(lines['Frame jitter'], undefined)
  assert.equal(lines.Failed, undefined)
})

test('a software decoder shows SW, and a failed sink says why', () => {
  const stats = statsWith({
    video: [videoSink({ decoder: 'libdav1d', hardware: false, failed: 'decoder' })]
  })
  const { row } = nativeStreamDebugRow('9:6', pictureEntry(), stats, undefined)
  const lines = byLabel(debugInfoRows({}, row))
  assert.deepEqual(lines.Codec.chip, { label: 'SW', tone: 'warn' })
  assert.equal(lines.Decoder.value, 'libdav1d')
  assert.equal(lines.Failed.value, 'decoder')
})

test('no drops shows a bare zero, and a negative offset keeps its sign', () => {
  const stats = statsWith({
    video: [
      videoSink({
        frames_dropped: { incomplete: 0, behind: 0, decode: 0, late: 0, no_surface: 0 },
        sync_offset_ms: -12.4
      })
    ]
  })
  const lines = byLabel(
    debugInfoRows({}, nativeStreamDebugRow('9:6', pictureEntry(), stats, undefined).row)
  )
  assert.equal(lines.Dropped.value, '0')
  assert.equal(lines.Dropped.tone, undefined)
  assert.equal(lines['Sync offset'].value, '-12 ms')
  assert.equal(lines['Sync hold'], undefined, 'no sound to hold it, no line')
})

test('a stream that fell back is shown as a Chromium stream that says so', () => {
  const chromiumRow = {
    direction: 'recv',
    codec: 'AV1',
    fellBack: true,
    metrics: {
      decoderImplementation: 'libdav1d',
      width: 1280,
      height: 720,
      fps: 30,
      recvKbps: 2000,
      framesDropped: 0
    }
  }
  const lines = byLabel(debugInfoRows({}, chromiumRow))
  assert.equal(lines.Path.value, 'Chromium (fell back from native)')
  assert.equal(lines.Decoder.value, 'libdav1d')
  assert.deepEqual(lines.Codec.chip, { label: 'SW', tone: 'warn' })
  assert.equal(lines['Sync offset'], undefined)
  // A Chromium stream that never was native says nothing of paths.
  const plain = byLabel(debugInfoRows({}, { ...chromiumRow, fellBack: undefined }))
  assert.equal(plain.Path, undefined)
})

test('rtcStats lists a native picture and a native sound under their own counters', () => {
  const stats = statsWith({ video: [videoSink()], sinks: [soundSink()] })
  const picture = nativeStreamConsumerStats(pictureEntry(), stats)
  assert.equal(picture.native, true)
  assert.equal(picture.consumerId, 'c57')
  assert.equal(picture.kind, 'video')
  assert.equal(picture.owner, PEER)
  assert.equal(picture.frameWidth, 1920)
  assert.equal(picture.framesDecoded, 597)
  assert.equal(picture.keyFramesDecoded, 1)
  assert.equal(picture.decoder, 'av1 (vaapi)')
  const sound = nativeStreamConsumerStats(soundEntry(), stats)
  assert.equal(sound.native, true)
  assert.equal(sound.kind, 'audio')
  assert.equal(sound.syncHoldMs, 35)
  assert.equal(sound.packetsReceived, 1000)
  // Before the process lists the sink the entry says what is missing instead of inventing it.
  const early = nativeStreamConsumerStats(pictureEntry(), statsWith())
  assert.equal(early.missing, 'sink stats')
})

test("streamSync lists a native picture's offset and a native sound's hold in place of the msid", () => {
  const stats = statsWith({ video: [videoSink()], sinks: [soundSink()] })
  const picture = nativeStreamSyncEntry(pictureEntry(), stats)
  assert.deepEqual(picture, {
    consumerId: 'c57',
    native: true,
    sinkNode: 57,
    codec: 'AV1',
    decoder: 'av1 (vaapi)',
    hardware: true,
    syncOffsetMs: 3,
    bufferDelayMs: 21.7,
    framesPresented: 596
  })
  const sound = nativeStreamSyncEntry(soundEntry(), stats)
  assert.deepEqual(sound, {
    consumerId: 'c58',
    native: true,
    sinkNode: 58,
    syncHoldMs: 35,
    delayMs: 80,
    targetDelayMs: 80
  })
  const nothing = nativeStreamSyncEntry(soundEntry(), null)
  assert.equal(nothing.syncHoldMs, null)
  assert.equal(nothing.delayMs, null)
})
