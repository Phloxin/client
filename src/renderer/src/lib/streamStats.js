// Browser-independent WebRTC stats calculations shared by the adaptive encoder
// policy and the diagnostics panel. Keeping the delta state in caller-owned
// maps lets independent pollers inspect the same sender without interfering.
import { videoCodecOf } from './soup/protocol.js'

// Short codec name (for example AV1, VP9, or H264), skipping RTX. H264 in the
// High profile is 'H264 High': its mime type is plain H264's.
export function codecLabel(rtpParameters) {
  const codec = rtpParameters?.codecs?.find(
    (codec) => typeof codec.mimeType === 'string' && !codec.mimeType.toLowerCase().endsWith('/rtx')
  )
  const label = codec?.mimeType.split('/')[1]
  return label && videoCodecOf(codec) === 'H264High' ? `${label} High` : label
}

const finiteOrNull = (value) => (Number.isFinite(value) ? value : null)

// Windowed rate in kbps from a cumulative byte counter.
function streamKbps(currentBytes, currentTimestamp, previous) {
  if (!previous) return null
  if (
    ![currentBytes, currentTimestamp, previous.bytes, previous.timestamp].every(Number.isFinite)
  ) {
    return null
  }
  const elapsedMs = currentTimestamp - previous.timestamp
  if (elapsedMs <= 0 || currentBytes < previous.bytes) return null
  return (8 * (currentBytes - previous.bytes)) / elapsedMs
}

// Windowed jitter-buffer delay in milliseconds: delta accumulated delay divided
// by the number of samples emitted during the same window.
export function jitterBufferAvgMs(currentDelay, currentEmitted, previous) {
  if (!previous) return null
  if (
    ![
      currentDelay,
      currentEmitted,
      previous.jitterBufferDelay,
      previous.jitterBufferEmittedCount
    ].every(Number.isFinite)
  ) {
    return null
  }
  const emittedDelta = currentEmitted - previous.jitterBufferEmittedCount
  if (emittedDelta <= 0) return null
  return ((currentDelay - previous.jitterBufferDelay) / emittedDelta) * 1000
}

// Chromium software encoders reported by getStats(). Unknown or empty values do
// not count as either hardware or software until the browser supplies a verdict.
const SOFTWARE_ENCODER_RE = /libaom|libvpx|openh264/i

function encoderIsHardware(implementation) {
  if (!implementation || implementation === 'unknown') return null
  return !SOFTWARE_ENCODER_RE.test(implementation)
}

function outboundLayerIsHigher(left, right) {
  const leftPixels = (Number(left?.frameWidth) || 0) * (Number(left?.frameHeight) || 0)
  const rightPixels = (Number(right?.frameWidth) || 0) * (Number(right?.frameHeight) || 0)
  if (leftPixels !== rightPixels) return leftPixels > rightPixels

  const leftFps = Number(left?.framesPerSecond) || 0
  const rightFps = Number(right?.framesPerSecond) || 0
  if (leftFps !== rightFps) return leftFps > rightFps

  // Dimensions can be missing briefly at startup. RIDs retain the usual
  // low -> medium -> full simulcast ordering.
  const ridRank = (rid) => ({ q: 0, h: 1, f: 2 })[String(rid ?? '').toLowerCase()] ?? 0
  return ridRank(left?.rid) > ridRank(right?.rid)
}

// Aggregate outbound video across simulcast encodings into one sample. The map
// is mutated in place and must belong exclusively to this poller.
export function computeOutboundVideoSample(stats, previousByOutboundId) {
  let fallbackRemoteInbound = null
  const remoteInboundByLocalId = new Map()
  for (const report of stats.values()) {
    if (report.type !== 'remote-inbound-rtp') continue
    fallbackRemoteInbound ??= report
    if (report.localId) remoteInboundByLocalId.set(report.localId, report)
  }

  const activeOutbound = []
  const activeOutboundIds = new Set()
  for (const report of stats.values()) {
    // Ignore separate RTX reports: they carry no encoded frames and would
    // corrupt primary-stream byte and frame deltas.
    if (report.type !== 'outbound-rtp' || report.kind !== 'video' || report.framesEncoded == null) {
      continue
    }
    const id = report.id ?? `ssrc:${report.ssrc ?? 'unknown'}`
    if (report.active === false) {
      previousByOutboundId.delete(id)
      continue
    }
    activeOutboundIds.add(id)
    activeOutbound.push({ id, stat: report })
  }

  for (const previousId of previousByOutboundId.keys()) {
    if (!activeOutboundIds.has(previousId)) previousByOutboundId.delete(previousId)
  }
  if (activeOutbound.length === 0) return null

  let totalEncodeTimeDelta = 0
  let totalFramesDelta = 0
  let hasEncodeDelta = false
  let totalSendKbps = 0
  let hasSendDelta = false
  let totalPacketsSent = 0
  let totalRetransmittedPacketsSent = 0
  let totalNackCount = 0
  let totalPliCount = 0
  let totalPacketsLost = 0
  let hasPacketsLost = false
  let highestActive = null
  let anyCpuLimited = false
  let anyBandwidthLimited = false
  const hardwareVerdicts = []

  for (const { id, stat } of activeOutbound) {
    const previous = previousByOutboundId.get(id)
    const framesDelta =
      previous && stat.framesEncoded >= previous.framesEncoded
        ? stat.framesEncoded - previous.framesEncoded
        : null
    const encodeTimeDelta =
      previous &&
      Number.isFinite(stat.totalEncodeTime) &&
      Number.isFinite(previous.totalEncodeTime) &&
      stat.totalEncodeTime >= previous.totalEncodeTime
        ? stat.totalEncodeTime - previous.totalEncodeTime
        : null
    const encodingKbps = streamKbps(stat.bytesSent, stat.timestamp, previous)

    if (framesDelta != null && encodeTimeDelta != null) {
      totalFramesDelta += framesDelta
      totalEncodeTimeDelta += encodeTimeDelta
      hasEncodeDelta = true
    }
    if (encodingKbps != null) {
      totalSendKbps += encodingKbps
      hasSendDelta = true
    }

    totalPacketsSent += stat.packetsSent ?? 0
    totalRetransmittedPacketsSent += stat.retransmittedPacketsSent ?? 0
    totalNackCount += stat.nackCount ?? 0
    totalPliCount += stat.pliCount ?? 0
    const remoteInbound =
      remoteInboundByLocalId.get(id) ?? (activeOutbound.length === 1 ? fallbackRemoteInbound : null)
    if (remoteInbound?.packetsLost != null) {
      totalPacketsLost += remoteInbound.packetsLost
      hasPacketsLost = true
    }

    const reason = stat.qualityLimitationReason
    anyCpuLimited ||= reason === 'cpu'
    anyBandwidthLimited ||= reason === 'bandwidth'
    hardwareVerdicts.push(encoderIsHardware(stat.encoderImplementation))
    if (highestActive == null || outboundLayerIsHigher(stat, highestActive.stat)) {
      highestActive = { id, stat }
    }

    previousByOutboundId.set(id, {
      totalEncodeTime: stat.totalEncodeTime ?? 0,
      framesEncoded: stat.framesEncoded ?? 0,
      bytes: stat.bytesSent ?? 0,
      timestamp: stat.timestamp
    })
  }

  const hardware = hardwareVerdicts.some((verdict) => verdict === false)
    ? false
    : hardwareVerdicts.length > 0 && hardwareVerdicts.every((verdict) => verdict === true)
      ? true
      : null
  const topRemoteInbound =
    (highestActive && remoteInboundByLocalId.get(highestActive.id)) ??
    (activeOutbound.length === 1 ? fallbackRemoteInbound : null)
  const qualityLimitationReason = anyCpuLimited
    ? 'cpu'
    : anyBandwidthLimited
      ? 'bandwidth'
      : highestActive?.stat.qualityLimitationReason

  return {
    implementation: highestActive?.stat.encoderImplementation,
    hardware,
    qualityLimitationReason,
    width: highestActive?.stat.frameWidth,
    height: highestActive?.stat.frameHeight,
    fps: highestActive?.stat.framesPerSecond,
    encodeMsPerFrame:
      hasEncodeDelta && totalFramesDelta > 0
        ? (totalEncodeTimeDelta * 1000) / totalFramesDelta
        : null,
    sendKbps: hasSendDelta ? totalSendKbps : null,
    packetsSent: totalPacketsSent,
    retransmittedPacketsSent: totalRetransmittedPacketsSent,
    nackCount: totalNackCount,
    pliCount: totalPliCount,
    rttMs: topRemoteInbound?.roundTripTime != null ? topRemoteInbound.roundTripTime * 1000 : null,
    packetsLost: hasPacketsLost ? totalPacketsLost : undefined,
    fractionLost: topRemoteInbound?.fractionLost,
    activeEncodings: activeOutbound.length
  }
}

// A native screen share's latest engine statistics (the sidecar's once-a-second
// `stats` event, snake_case) in the same shape computeOutboundVideoSample gives
// a browser share, so the two read alike. The frame rate is the frames sent over
// the time between this and `previous` (the engine's own clock), null on the
// first sample or after a reset. `native` marks it: the encoder is the engine's,
// and whether that is hardware is not reported.
export function extractNativeSendMetrics(stats, previous) {
  if (!stats) return { metrics: {}, snapshot: previous ?? null }
  const frames = counterDelta(stats.frames_sent, previous?.frames)
  const elapsedMs = counterDelta(stats.ms_since_open, previous?.ms)
  const outputBps = finiteOrNull(stats.encoder_output_bps)
  const skipped =
    (Number.isFinite(stats.frames_skipped_backlog) ? stats.frames_skipped_backlog : 0) +
    (Number.isFinite(stats.frames_skipped_rate) ? stats.frames_skipped_rate : 0)
  return {
    metrics: {
      native: true,
      implementation: 'Pylon native engine',
      hardware: null,
      width: finiteOrNull(stats.encoded_width),
      height: finiteOrNull(stats.encoded_height),
      fps: frames != null && elapsedMs ? (frames * 1000) / elapsedMs : null,
      sendKbps: outputBps == null ? null : outputBps / 1000,
      encodeMsPerFrame: finiteOrNull(stats.encode_ms_median),
      availableOutgoingBitrate: finiteOrNull(stats.bandwidth_estimate_bps),
      rttMs: finiteOrNull(stats.rtt_ms),
      fractionLost: finiteOrNull(stats.loss_fraction),
      framesSkipped: skipped,
      frameIntervalP95Ms: finiteOrNull(stats.frame_interval_ms_p95),
      captureBufferPath: stats.capture_buffer_path ?? null,
      nackCount: finiteOrNull(stats.nacks),
      pliCount: finiteOrNull(stats.plis)
    },
    snapshot: { frames: stats.frames_sent, ms: stats.ms_since_open }
  }
}

// A native screen share's sound, from the `audio` part of the engine's latest statistics
// (snake_case, null while it sends none), in extractSendAudioMetrics's shape where the two
// have the same number. The engine's own: the time from capture to the encoder and the encode
// per 20 ms frame (medians), frames sent and how many were silence, frames dropped before
// sending (capture queue full, too late, not sealed).
export function extractNativeSendAudioMetrics(audio) {
  const engine = { native: true, implementation: 'Pylon native engine' }
  if (!audio) return engine
  const dropped = [
    audio.frames_dropped_capture,
    audio.frames_dropped_stale,
    audio.frames_dropped_encryption
  ]
  const bitrateBps = finiteOrNull(audio.bitrate_bps)
  return {
    ...engine,
    sendKbps: bitrateBps == null ? null : bitrateBps / 1000,
    packetsSent: finiteOrNull(audio.packets_sent),
    framesSent: finiteOrNull(audio.frames_sent),
    silenceFramesSent: finiteOrNull(audio.silence_frames_sent),
    framesDropped: dropped.some(Number.isFinite)
      ? dropped.reduce((sum, count) => sum + (Number.isFinite(count) ? count : 0), 0)
      : null,
    captureDelayMs: finiteOrNull(audio.capture_delay_ms_median),
    encodeMs: finiteOrNull(audio.encode_ms_median)
  }
}

export function extractSendAudioMetrics(report, previous) {
  let outbound = null
  let remoteInbound = null
  for (const stat of report.values()) {
    if (stat.type === 'outbound-rtp' && stat.kind === 'audio') outbound = stat
    else if (stat.type === 'remote-inbound-rtp' && stat.kind === 'audio') remoteInbound = stat
  }
  const metrics = {
    sendKbps: outbound ? streamKbps(outbound.bytesSent, outbound.timestamp, previous) : null,
    packetsSent: outbound?.packetsSent ?? null,
    targetBitrate: outbound?.targetBitrate ?? null,
    rttMs: remoteInbound?.roundTripTime != null ? remoteInbound.roundTripTime * 1000 : null,
    jitterMs: remoteInbound?.jitter != null ? remoteInbound.jitter * 1000 : null,
    packetsLost: remoteInbound?.packetsLost ?? null,
    fractionLost: remoteInbound?.fractionLost ?? null
  }
  const snapshot = outbound
    ? { bytes: outbound.bytesSent, timestamp: outbound.timestamp }
    : (previous ?? null)
  return { metrics, snapshot }
}

// The standard deviation in milliseconds of the time between frames over a window:
// from the deltas of totalInterFrameDelay and totalSquaredInterFrameDelay (seconds) and
// of framesDecoded, the count Chromium records the delays over. Null when a field is missing
// at either end, a counter went backwards, or fewer than two frames came. An even 60 is about
// 0, frames alternating 17 and 33 ms are 8.
export function frameJitterMs(current, previous) {
  const sum = counterDelta(current?.totalInterFrameDelay, previous?.totalInterFrameDelay)
  const squares = counterDelta(
    current?.totalSquaredInterFrameDelay,
    previous?.totalSquaredInterFrameDelay
  )
  const frames = counterDelta(current?.framesDecoded, previous?.framesDecoded)
  if (sum == null || squares == null || frames == null || frames < 2) return null
  const mean = sum / frames
  return Math.sqrt(Math.max(0, squares / frames - mean * mean)) * 1000
}

// What frameJitterMs needs of an inbound-rtp at the start of the next window.
export function interFrameSnapshot(inbound) {
  return {
    totalInterFrameDelay: inbound?.totalInterFrameDelay,
    totalSquaredInterFrameDelay: inbound?.totalSquaredInterFrameDelay,
    framesDecoded: inbound?.framesDecoded
  }
}

export function extractRecvVideoMetrics(report, previous) {
  let inbound = null
  for (const stat of report.values()) {
    if (stat.type === 'inbound-rtp' && stat.kind === 'video') {
      inbound = stat
      break
    }
  }
  if (!inbound) return { metrics: {}, snapshot: previous ?? null }

  return {
    metrics: {
      recvKbps: streamKbps(inbound.bytesReceived, inbound.timestamp, previous),
      fps: inbound.framesPerSecond ?? null,
      width: inbound.frameWidth ?? null,
      height: inbound.frameHeight ?? null,
      framesDecoded: inbound.framesDecoded ?? null,
      framesDropped: inbound.framesDropped ?? null,
      freezeCount: inbound.freezeCount ?? null,
      totalFreezesDuration: inbound.totalFreezesDuration ?? null,
      frameJitterMs: frameJitterMs(inbound, previous),
      keyFramesDecoded: inbound.keyFramesDecoded ?? null,
      pliCount: inbound.pliCount ?? null,
      nackCount: inbound.nackCount ?? null,
      packetsLost: inbound.packetsLost ?? null,
      jitterMs: inbound.jitter != null ? inbound.jitter * 1000 : null,
      jitterBufferMs: jitterBufferAvgMs(
        inbound.jitterBufferDelay,
        inbound.jitterBufferEmittedCount,
        previous
      ),
      decoderImplementation: inbound.decoderImplementation ?? null
    },
    snapshot: {
      bytes: inbound.bytesReceived,
      timestamp: inbound.timestamp,
      jitterBufferDelay: inbound.jitterBufferDelay,
      jitterBufferEmittedCount: inbound.jitterBufferEmittedCount,
      ...interFrameSnapshot(inbound)
    }
  }
}

// Windowed delta of a monotonic cumulative counter. Null when either end is
// missing or the counter went backwards (a reset, or a stat the browser stopped
// reporting) — a negative "delta" would read as a healthy zero on a chart.
function counterDelta(current, previous) {
  if (!Number.isFinite(current) || !Number.isFinite(previous)) return null
  return current >= previous ? current - previous : null
}

// Average delay in ms AFTER the jitter buffer: how long an emitted sample sat in
// the render path before it was actually played. Paired with jitterBufferMs it
// says WHERE latency lives — NetEq (jitterBufferMs) or the playout path
// (playoutMs), which for us is the track -> Web Audio FIFO plus the device
// buffer. Both are needed; either alone can look fine while the other bloats.
function playoutAvgMs(playout, previous) {
  if (!playout) return null
  const deltaDelay = counterDelta(playout.totalPlayoutDelay, previous?.totalPlayoutDelay)
  const deltaSamples = counterDelta(playout.totalSamplesCount, previous?.totalSamplesCount)
  if (deltaDelay == null || !deltaSamples) return null
  return (deltaDelay / deltaSamples) * 1000
}

export function extractRecvAudioMetrics(report, previous) {
  let inbound = null
  let playout = null
  for (const stat of report.values()) {
    if (stat.type === 'inbound-rtp' && stat.kind === 'audio') inbound = stat
    else if (stat.type === 'media-playout') playout = stat
  }
  if (!inbound) return { metrics: {}, snapshot: previous ?? null }

  return {
    metrics: {
      recvKbps: streamKbps(inbound.bytesReceived, inbound.timestamp, previous),
      packetsReceived: inbound.packetsReceived ?? null,
      packetsLost: inbound.packetsLost ?? null,
      jitterMs: inbound.jitter != null ? inbound.jitter * 1000 : null,
      jitterBufferMs: jitterBufferAvgMs(
        inbound.jitterBufferDelay,
        inbound.jitterBufferEmittedCount,
        previous
      ),
      playoutMs: playoutAvgMs(playout, previous),
      // Packets NetEq threw away rather than played: a buffer overflow flush, or
      // a retransmit that arrived past its playout deadline. Discards are how a
      // bloated buffer shrinks WITHOUT the accel counter moving — speech at
      // normal speed with pieces cut out, which also sounds rushed.
      packetsDiscardedDelta: counterDelta(inbound.packetsDiscarded, previous?.packetsDiscarded),
      concealedSamplesDelta: counterDelta(inbound.concealedSamples, previous?.concealedSamples),
      // NetEq's two time-scaling operations, in samples per tick. Accelerate
      // DELETES samples to drain an over-full buffer faster than realtime — that
      // is exactly the "delayed, then sped up to catch up" complaint, and this
      // counter is the only thing that distinguishes it from plain concealment.
      // Decelerate INSERTS samples to stretch audio while the buffer refills.
      acceleratedSamplesDelta: counterDelta(
        inbound.removedSamplesForAcceleration,
        previous?.removedSamplesForAcceleration
      ),
      deceleratedSamplesDelta: counterDelta(
        inbound.insertedSamplesForDeceleration,
        previous?.insertedSamplesForDeceleration
      ),
      concealmentEvents: inbound.concealmentEvents ?? null,
      audioLevel: inbound.audioLevel ?? null
    },
    snapshot: {
      bytes: inbound.bytesReceived,
      timestamp: inbound.timestamp,
      jitterBufferDelay: inbound.jitterBufferDelay,
      jitterBufferEmittedCount: inbound.jitterBufferEmittedCount,
      concealedSamples: inbound.concealedSamples,
      packetsDiscarded: inbound.packetsDiscarded,
      removedSamplesForAcceleration: inbound.removedSamplesForAcceleration,
      insertedSamplesForDeceleration: inbound.insertedSamplesForDeceleration,
      totalPlayoutDelay: playout?.totalPlayoutDelay,
      totalSamplesCount: playout?.totalSamplesCount
    }
  }
}

// Transport-wide health for the voice connection indicator. Takes one
// transport-level getStats() report (the whole peer connection, so every
// stream on it plus the ICE candidate pair) and returns the selected pair's
// RTT and audio packet loss in both directions. inboundLoss is the fraction of
// audio packets lost since `previous` (summed across every received mic);
// outboundLoss is the worst receiver-reported fractionLost on what we send.
export function extractTransportHealth(report, previous) {
  let selectedPairId = null
  for (const stat of report.values()) {
    if (stat.type === 'transport' && stat.selectedCandidatePairId) {
      selectedPairId = stat.selectedCandidatePairId
    }
  }
  let pair = selectedPairId ? report.get(selectedPairId) : null
  let lost = 0
  let received = 0
  let hasInbound = false
  let outboundLoss = null
  for (const stat of report.values()) {
    if (!pair && stat.type === 'candidate-pair' && stat.nominated && stat.state === 'succeeded') {
      pair = stat
    } else if (stat.type === 'inbound-rtp' && stat.kind === 'audio') {
      hasInbound = true
      lost += stat.packetsLost ?? 0
      received += stat.packetsReceived ?? 0
    } else if (
      stat.type === 'remote-inbound-rtp' &&
      stat.kind === 'audio' &&
      typeof stat.fractionLost === 'number'
    ) {
      outboundLoss = Math.max(outboundLoss ?? 0, stat.fractionLost)
    }
  }

  let inboundLoss = null
  if (hasInbound && previous) {
    // A consumer leaving shrinks the sums; treat that tick as no data rather
    // than a negative delta.
    const dLost = lost - previous.lost
    const dReceived = received - previous.received
    if (dLost >= 0 && dReceived >= 0 && dLost + dReceived > 0) {
      inboundLoss = dLost / (dLost + dReceived)
    }
  }

  const rtt = pair?.currentRoundTripTime
  return {
    metrics: {
      rttMs: typeof rtt === 'number' ? rtt * 1000 : null,
      inboundLoss,
      outboundLoss
    },
    snapshot: hasInbound ? { lost, received } : null
  }
}

// Bucket a voice connection sample into good / fair / poor for the indicator.
// 'unknown' until there is an RTT to judge by. Thresholds are rules of thumb:
// past ~150ms conversation starts to feel laggy, past ~2% loss Opus
// concealment becomes audible.
export function voiceConnectionQuality({ rttMs, lossFraction } = {}) {
  if (rttMs == null) return 'unknown'
  const loss = lossFraction ?? 0
  if (rttMs > 300 || loss > 0.08) return 'poor'
  if (rttMs > 150 || loss > 0.02) return 'fair'
  return 'good'
}
