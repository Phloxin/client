// The pictures and streams' sounds the native call receives, as the debug panel's rows and the e2e
// hooks' sync entries: from the voice process's last `stats` (nativeVoiceStats.js reads them) and
// the entry soup/index.js keeps of the sink. No browser API here, so node:test drives it.
//   node --test src/renderer/src/lib/soup/nativeStreamRows.test.mjs
import { codecLabel } from '../streamStats.js'
import {
  nativeConsumerStats,
  nativeRecvAudioMetrics,
  nativeRecvVideoMetrics,
  nativeSinkStats,
  nativeVideoSinkStats
} from './nativeVoiceStats.js'

const finiteOrNull = (value) => (Number.isFinite(value) ? value : null)

// The sound of the stream a picture belongs to, in `stats.receive.sinks`: how much of its delay is
// there to hold it to the picture. Null for a webcam, a stream without sound and a sound not in a
// sync group yet.
function streamSoundHold(stats, streamKey) {
  if (streamKey == null || !Array.isArray(stats?.receive?.sinks)) return null
  const sound = stats.receive.sinks.find(
    (sink) => sink?.kind === 'stream_audio' && sink.stream_key === streamKey
  )
  return finiteOrNull(sound?.sync_hold_ms)
}

// One received picture or stream's sound of the native call as the debug panel's row, with the
// fields of a Chromium consumer's row (soup/streamDiagnostics.js) and `metrics.native`.
//   entry     the sink's entry in soup's remoteConsumers: { consumer, consumerId, sinkNode, kind,
//             clientId, producedType, serverPaused, viewRole, decoder }; `decoder` is the last
//             video_sink_opened's word, which stands in until the stats name the decoder
//   stats     the process's last `stats`, or null
//   previous  the snapshot this returned for the same sink the tick before (a sound's rates)
// A number the process did not give is null, so the panel leaves it out.
export function nativeStreamDebugRow(producerId, entry, stats, previous) {
  const video = entry.kind === 'video'
  const base = {
    key: `recv:${entry.consumerId}`,
    direction: 'recv',
    kind: entry.kind,
    producedType: entry.producedType,
    producerId,
    consumerId: entry.consumerId,
    clientId: entry.clientId,
    codec: codecLabel(entry.consumer?.rtpParameters) ?? null
  }
  if (video) {
    base.paused = entry.serverPaused
    base.viewRole = entry.viewRole
    const sink = nativeVideoSinkStats(stats, entry.sinkNode)
    const { metrics } = nativeRecvVideoMetrics(sink)
    metrics.native = true
    if (metrics.decoderImplementation == null && entry.decoder) {
      metrics.decoderImplementation = entry.decoder.decoder ?? null
      metrics.hardware =
        typeof entry.decoder.hardware === 'boolean' ? entry.decoder.hardware : metrics.hardware
    }
    metrics.hardware ??= null
    metrics.syncHoldMs = streamSoundHold(stats, sink?.stream_key)
    if (base.codec == null) base.codec = metrics.codec ?? entry.decoder?.codec ?? null
    return { row: { ...base, metrics }, snapshot: null }
  }
  const sink = nativeSinkStats(stats, entry.sinkNode)
  const { metrics, snapshot } = nativeRecvAudioMetrics(
    sink,
    stats?.receive?.ms_since_open,
    previous,
    stats?.speaker?.lead_ms ?? null
  )
  return { row: { ...base, metrics: { ...metrics, native: true } }, snapshot }
}

// A picture or a stream's sound of the native call as pylonTest.rtcStats() lists a consumer.
export function nativeStreamConsumerStats(entry, stats) {
  const sink =
    entry.kind === 'video'
      ? nativeVideoSinkStats(stats, entry.sinkNode)
      : nativeSinkStats(stats, entry.sinkNode)
  return nativeConsumerStats(entry, sink)
}

// What pylonTest.streamSync() lists of a received stream's picture or sound that the native call
// receives, in the place of Chromium's msid and inbound fields (a native sink has neither): the
// process's own numbers of that sink. Null numbers where the process says none.
export function nativeStreamSyncEntry(entry, stats) {
  const base = { consumerId: entry.consumerId, native: true, sinkNode: entry.sinkNode }
  if (entry.kind === 'video') {
    const sink = nativeVideoSinkStats(stats, entry.sinkNode)
    return {
      ...base,
      codec: sink?.codec ?? entry.decoder?.codec ?? null,
      decoder: sink?.decoder ?? entry.decoder?.decoder ?? null,
      hardware:
        typeof sink?.hardware === 'boolean' ? sink.hardware : (entry.decoder?.hardware ?? null),
      syncOffsetMs: finiteOrNull(sink?.sync_offset_ms),
      bufferDelayMs: finiteOrNull(sink?.buffer_delay_ms),
      framesPresented: finiteOrNull(sink?.frames_presented)
    }
  }
  const sink = nativeSinkStats(stats, entry.sinkNode)
  return {
    ...base,
    syncHoldMs: finiteOrNull(sink?.sync_hold_ms),
    delayMs: finiteOrNull(sink?.delay_ms),
    targetDelayMs: finiteOrNull(sink?.target_delay_ms)
  }
}
