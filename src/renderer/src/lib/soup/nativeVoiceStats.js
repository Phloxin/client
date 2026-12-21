// The native voice process's `stats` (PROTOCOL.md, "`stats` in a voice process") read in the
// shapes the app's readers of Chromium's getStats() already take: the stream debug panel's rows,
// the connection indicator's sample, the e2e hooks' consumers and producers. And the "no audio"
// check of a remote microphone the process plays, the counterpart of soup/index.js's check of a
// Chromium consumer. No browser API here, so node:test drives it.
//   node --test src/renderer/src/lib/soup/nativeVoiceStats.test.mjs
import { extractNativeSendAudioMetrics } from '../streamStats.js'

const finiteOrNull = (value) => (Number.isFinite(value) ? value : null)
// Chromium counts concealed audio in samples at 48 kHz; the process in milliseconds.
const SAMPLES_PER_MS = 48

// Every decrypt drop of a sink, whatever its reason; 0 without any.
export function decryptDropTotal(drops) {
  if (!drops || typeof drops !== 'object') return 0
  let total = 0
  for (const count of Object.values(drops)) if (Number.isFinite(count)) total += count
  return total
}

// The sink's entry of `stats.receive.sinks` (a microphone's or a stream's sound), or null (not added yet, or no stats yet).
export function nativeSinkStats(stats, sinkNode) {
  const sinks = stats?.receive?.sinks
  if (!Array.isArray(sinks)) return null
  return sinks.find((sink) => sink?.sink === sinkNode) ?? null
}

// The sink's entry of `stats.receive.video_sinks`, or null (not added yet, or no stats yet).
export function nativeVideoSinkStats(stats, sinkNode) {
  const sinks = stats?.receive?.video_sinks
  if (!Array.isArray(sinks)) return null
  return sinks.find((sink) => sink?.sink === sinkNode) ?? null
}

const DROP_REASONS = ['incomplete', 'behind', 'decode', 'late', 'no_surface']
const stringOrNull = (value) => (typeof value === 'string' ? value : null)

// One entry of `receive.video_sinks`, every field of it and none other, under the names the app's
// readers use (camelCase; the reasons inside `decryptDrops` and `framesDropped` as the protocol
// names them). A number the process did not give is null, a drop counter 0. `failed` is false or
// the reason of the sink's video_sink_failed.
export function nativeVideoSinkRow(sink) {
  const dropped = sink.frames_dropped ?? {}
  return {
    sink: finiteOrNull(sink.sink),
    client: stringOrNull(sink.client),
    kind: stringOrNull(sink.kind),
    streamKey: stringOrNull(sink.stream_key),
    codec: stringOrNull(sink.codec),
    decoder: stringOrNull(sink.decoder),
    hardware: typeof sink.hardware === 'boolean' ? sink.hardware : null,
    failed: typeof sink.failed === 'string' ? sink.failed : sink.failed === false ? false : null,
    width: finiteOrNull(sink.width),
    height: finiteOrNull(sink.height),
    packets: finiteOrNull(sink.packets),
    bytes: finiteOrNull(sink.bytes),
    bitrateBps: finiteOrNull(sink.bitrate_bps),
    packetsLost: finiteOrNull(sink.packets_lost),
    lossFraction: finiteOrNull(sink.loss_fraction),
    nacks: finiteOrNull(sink.nacks),
    plis: finiteOrNull(sink.plis),
    keyFrames: finiteOrNull(sink.key_frames),
    decryptDrops: { ...(sink.decrypt_drops ?? {}) },
    framesReceived: finiteOrNull(sink.frames_received),
    framesDecoded: finiteOrNull(sink.frames_decoded),
    framesPresented: finiteOrNull(sink.frames_presented),
    framesDropped: Object.fromEntries(
      DROP_REASONS.map((reason) => [reason, Number.isFinite(dropped[reason]) ? dropped[reason] : 0])
    ),
    receivedFps: finiteOrNull(sink.received_fps),
    decodedFps: finiteOrNull(sink.decoded_fps),
    presentedFps: finiteOrNull(sink.presented_fps),
    jitterMs: finiteOrNull(sink.jitter_ms),
    bufferDelayMs: finiteOrNull(sink.buffer_delay_ms),
    decodeMsMedian: finiteOrNull(sink.decode_ms_median),
    decodeMsMax: finiteOrNull(sink.decode_ms_max),
    syncOffsetMs: finiteOrNull(sink.sync_offset_ms),
    surfacesHeld: finiteOrNull(sink.surfaces_held)
  }
}

// ---- the stream debug panel ----------------------------------------------------------------

// A remote microphone the process plays, in extractRecvAudioMetrics's shape where the two have
// the same number, from its sink's stats and `atMs`, the receive session's ms_since_open. The
// process's own: decrypt drops, frames rebuilt from FEC, its buffer's target, underruns. What
// Chromium has and the process does not (discards, time-scaling, the receiver's level) is null.
// `speakerLeadMs` (stats.speaker.lead_ms) is the time after the buffer, Chromium's playout delay.
export function nativeRecvAudioMetrics(sink, atMs, previous, speakerLeadMs = null) {
  if (!sink) return { metrics: {}, snapshot: previous ?? null }
  let recvKbps = null
  if (previous && Number.isFinite(atMs) && Number.isFinite(sink.bytes)) {
    const elapsedMs = atMs - previous.atMs
    if (elapsedMs > 0 && sink.bytes >= previous.bytes) {
      recvKbps = (8 * (sink.bytes - previous.bytes)) / elapsedMs
    }
  }
  let concealedSamplesDelta = null
  if (previous && Number.isFinite(sink.concealed_ms) && Number.isFinite(previous.concealedMs)) {
    const delta = sink.concealed_ms - previous.concealedMs
    if (delta >= 0) concealedSamplesDelta = Math.round(delta * SAMPLES_PER_MS)
  }
  return {
    metrics: {
      native: true,
      recvKbps,
      packetsReceived: finiteOrNull(sink.packets),
      packetsLost: finiteOrNull(sink.lost),
      jitterMs: finiteOrNull(sink.jitter_ms),
      jitterBufferMs: finiteOrNull(sink.delay_ms),
      targetDelayMs: finiteOrNull(sink.target_delay_ms),
      playoutMs: finiteOrNull(speakerLeadMs),
      packetsDiscardedDelta: null,
      concealedSamplesDelta,
      acceleratedSamplesDelta: null,
      deceleratedSamplesDelta: null,
      concealmentEvents: null,
      audioLevel: null,
      fecRecovered: finiteOrNull(sink.fec_recovered),
      lossFraction: finiteOrNull(sink.loss_fraction),
      decryptDrops: decryptDropTotal(sink.decrypt_drops),
      underruns: finiteOrNull(sink.underruns),
      sinkKind: stringOrNull(sink.kind),
      streamKey: stringOrNull(sink.stream_key),
      syncHoldMs: finiteOrNull(sink.sync_hold_ms)
    },
    snapshot: {
      atMs: Number.isFinite(atMs) ? atMs : (previous?.atMs ?? null),
      bytes: finiteOrNull(sink.bytes),
      concealedMs: finiteOrNull(sink.concealed_ms)
    }
  }
}

// A video sink the process decodes, in extractRecvVideoMetrics's shape where the two have the same
// number, from its entry of `stats.receive.video_sinks`, then the process's own (decoder and
// whether the GPU decodes, pictures received, decoded and handed out with their rates, why
// pictures were dropped, decode times, the lead over its sound, surfaces the host holds).
// Chromium's freezes and its frame jitter (a spread of the gaps between pictures) are null: the
// process measures other things. It gives its rates itself, so there is no snapshot to keep.
export function nativeRecvVideoMetrics(sink) {
  if (!sink) return { metrics: {}, snapshot: null }
  const row = nativeVideoSinkRow(sink)
  const dropped = Object.values(row.framesDropped).reduce((sum, count) => sum + count, 0)
  return {
    metrics: {
      native: true,
      recvKbps: row.bitrateBps == null ? null : row.bitrateBps / 1000,
      fps: row.presentedFps,
      width: row.width,
      height: row.height,
      framesDecoded: row.framesDecoded,
      framesDropped: dropped,
      freezeCount: null,
      totalFreezesDuration: null,
      frameJitterMs: null,
      keyFramesDecoded: row.keyFrames,
      pliCount: row.plis,
      nackCount: row.nacks,
      packetsLost: row.packetsLost,
      jitterMs: row.jitterMs,
      jitterBufferMs: row.bufferDelayMs,
      decoderImplementation: row.decoder,
      codec: row.codec,
      hardware: row.hardware,
      failed: row.failed,
      sinkKind: row.kind,
      streamKey: row.streamKey,
      packetsReceived: row.packets,
      lossFraction: row.lossFraction,
      decryptDrops: decryptDropTotal(row.decryptDrops),
      framesReceived: row.framesReceived,
      framesPresented: row.framesPresented,
      framesDroppedByReason: row.framesDropped,
      receivedFps: row.receivedFps,
      decodedFps: row.decodedFps,
      presentedFps: row.presentedFps,
      decodeMsMedian: row.decodeMsMedian,
      decodeMsMax: row.decodeMsMax,
      syncOffsetMs: row.syncOffsetMs,
      surfacesHeld: row.surfacesHeld
    },
    snapshot: null
  }
}

// Our microphone as the process sends it (`stats.mic`), in extractSendAudioMetrics's shape where
// the two have the same number, with the native engine's own numbers as a native share's sound
// has them (extractNativeSendAudioMetrics). Silence frames are its DTX packets.
export function nativeMicMetrics(mic) {
  if (!mic) return extractNativeSendAudioMetrics(null)
  const rtt = finiteOrNull(mic.rtt_ms)
  return {
    ...extractNativeSendAudioMetrics({ ...mic, silence_frames_sent: mic.dtx_frames_sent }),
    targetBitrate: finiteOrNull(mic.encoder_bitrate_bps),
    rttMs: rtt,
    jitterMs: finiteOrNull(mic.jitter_ms),
    packetsLost: finiteOrNull(mic.packets_lost),
    fractionLost: finiteOrNull(mic.loss_fraction),
    muted: mic.muted === true
  }
}

// ---- the connection indicator --------------------------------------------------------------

// extractTransportHealth's sample from the process's stats: the round trip of our microphone's
// transport, the loss of what we send as the node reports it, and the fraction of the others'
// microphones lost since `previous` (every sink summed: packets that came and frames whose packet
// did not). Null where the process has no number yet. A sink going makes the sums shrink: that
// interval is no data, as for Chromium.
export function nativeConnectionSample(stats, previous) {
  const mic = stats?.mic ?? null
  const sinks = Array.isArray(stats?.receive?.sinks) ? stats.receive.sinks : null
  let snapshot = null
  let inboundLoss = null
  if (sinks && sinks.length > 0) {
    let lost = 0
    let received = 0
    for (const sink of sinks) {
      lost += Number.isFinite(sink?.lost) ? sink.lost : 0
      received += Number.isFinite(sink?.packets) ? sink.packets : 0
    }
    snapshot = { lost, received }
    if (previous) {
      const dLost = lost - previous.lost
      const dReceived = received - previous.received
      if (dLost >= 0 && dReceived >= 0 && dLost + dReceived > 0) {
        inboundLoss = dLost / (dLost + dReceived)
      }
    }
  }
  return {
    metrics: {
      rttMs: finiteOrNull(mic?.rtt_ms),
      inboundLoss,
      outboundLoss: finiteOrNull(mic?.loss_fraction)
    },
    snapshot
  }
}

// ---- the e2e hooks -------------------------------------------------------------------------

// A sink of the process as pylonTest.rtcStats() lists a consumer: a remote microphone or a
// stream's sound (`entry.kind` absent or "audio") or a video sink (`entry.kind` "video"). The
// counts a scenario reads (packets received and lost, bytes) where Chromium's inbound-rtp has
// them, null for the other medium's, and the process's own (decrypt drops by reason, the audio
// buffer's delay, underruns, a video sink's decoder, pictures and their drops).
export function nativeConsumerStats(entry, sink) {
  const video = entry.kind === 'video'
  const base = {
    consumerId: entry.consumerId,
    kind: video ? 'video' : 'audio',
    owner: entry.clientId == null ? null : String(entry.clientId),
    native: true,
    sinkNode: entry.sinkNode
  }
  if (!sink) return { ...base, missing: 'sink stats' }
  if (video) {
    // The row's own fields, under the app's names where Chromium's consumers have the same number.
    const { kind: sinkKind, ...row } = nativeVideoSinkRow(sink)
    return {
      ...base,
      ...row,
      sinkKind,
      keyFramesDecoded: row.keyFrames,
      pliCount: row.plis,
      freezeCount: null,
      frameJitterMs: null,
      frameWidth: row.width,
      frameHeight: row.height,
      packetsReceived: row.packets,
      bytesReceived: row.bytes
    }
  }
  return {
    ...base,
    framesDecoded: null,
    keyFramesDecoded: null,
    pliCount: null,
    freezeCount: null,
    frameJitterMs: null,
    frameWidth: null,
    frameHeight: null,
    packetsLost: finiteOrNull(sink.lost),
    packetsReceived: finiteOrNull(sink.packets),
    bytesReceived: finiteOrNull(sink.bytes),
    decryptDrops: { ...(sink.decrypt_drops ?? {}) },
    concealedMs: finiteOrNull(sink.concealed_ms),
    delayMs: finiteOrNull(sink.delay_ms),
    underruns: finiteOrNull(sink.underruns),
    sinkKind: stringOrNull(sink.kind),
    streamKey: stringOrNull(sink.stream_key),
    syncHoldMs: finiteOrNull(sink.sync_hold_ms)
  }
}

// Our microphone in the process as pylonTest.rtcStats() lists a producer.
export function nativeProducerStats(sourceId, mic) {
  const base = {
    producerId: sourceId,
    kind: 'audio',
    produced: 'Audio',
    paused: mic ? mic.muted === true : null,
    native: true
  }
  if (!mic) return { ...base, missing: 'mic stats' }
  return {
    ...base,
    codec: 'audio/opus',
    opus: mic.opus ?? null,
    framesEncoded: finiteOrNull(mic.frames_encoded),
    framesSent: finiteOrNull(mic.frames_sent),
    packetsSent: finiteOrNull(mic.packets_sent),
    bytesSent: finiteOrNull(mic.bytes_sent),
    dtxFramesSent: finiteOrNull(mic.dtx_frames_sent),
    framesDroppedEncryption: finiteOrNull(mic.frames_dropped_encryption)
  }
}

// ---- "no audio" --------------------------------------------------------------------------------

// A window is bad, as for a Chromium consumer, after this many in a row the sink is made again.
export const NATIVE_HEALTH_STRIKES = 2
// The buffer's delay past which it is broken, not working (as AUDIO_HEALTH_BAD_DELAY_SEC).
export const NATIVE_HEALTH_BAD_DELAY_MS = 1000

// One window of a remote microphone the process plays. `health` is the sink's own state (kept
// by the caller, empty at first); `sample`:
//   packets, decryptDrops  its counters now (decryptDropTotal's)
//   delayMs                its buffer's delay now, or null
//   expectsAudio           whether packets must be coming: the node counts its owner as speaking
//                          (which needs an unpaused microphone sending sound), we are not
//                          deafened (the node pauses our sinks then) and the receive transport
//                          is connected
// Bad: no packet in a window that expected audio at both ends (DTX silence and a muted owner
// never expect it, so they never count); decrypt drops that grew; a delay past the limit.
// Returns null, or why the sink should be made again once a kind of bad window came
// NATIVE_HEALTH_STRIKES times in a row. The first sample only sets the baseline.
export function evaluateNativeSinkHealth(health, sample, { strikes = NATIVE_HEALTH_STRIKES } = {}) {
  const previous = health.previous
  health.previous = sample
  if (!previous) return null
  const dPackets = sample.packets - previous.packets
  const dDrops = sample.decryptDrops - previous.decryptDrops
  const silent = previous.expectsAudio === true && sample.expectsAudio === true && !(dPackets > 0)
  health.silentStrikes = silent ? (health.silentStrikes ?? 0) + 1 : 0
  health.dropStrikes = dDrops > 0 ? (health.dropStrikes ?? 0) + 1 : 0
  // The delay is the buffer's as of the last frame played: it says something only about a window
  // with packets in it. A window without packets, or without a figure, breaks the row.
  const late =
    dPackets > 0 && Number.isFinite(sample.delayMs) && sample.delayMs > NATIVE_HEALTH_BAD_DELAY_MS
  health.delayStrikes = late ? (health.delayStrikes ?? 0) + 1 : 0
  if (health.silentStrikes >= strikes) {
    return `no packets while its owner speaks (${health.silentStrikes} bad windows)`
  }
  if (health.dropStrikes >= strikes) {
    return `decrypt drops growing (${dDrops} in the last window)`
  }
  if ((health.delayStrikes ?? 0) >= strikes) {
    return `buffer delay ${Math.round(sample.delayMs)} ms`
  }
  return null
}
